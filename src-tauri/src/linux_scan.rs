//! Linux system scan (ADL-0016): which package managers exist, which packages the user installed on
//! purpose, and which configuration files and folders are worth backing up.
//!
//! Everything here is pure text parsing plus a [`CmdRunner`], so it compiles and is tested on every
//! OS with mocked command output. Only [`SystemRunner`] starts a process, and only `platform::linux`
//! (the Linux build) uses it. The commands are read-only queries.

// Only the Linux build calls the real system bindings; the parsers are built and tested everywhere.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::migrate::packages::Pm;
use crate::models::{InstalledApp, RegistryHive};
use crate::pkgsource::InstallSource;

/// Runs a read-only query and returns its text output (`None`: the tool is missing or failed).
pub trait CmdRunner {
    fn run(&self, program: &str, args: &[&str]) -> Option<String>;
}

pub struct SystemRunner;

impl CmdRunner for SystemRunner {
    fn run(&self, program: &str, args: &[&str]) -> Option<String> {
        let out = std::process::Command::new(program).args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// One package the user installed on purpose, with the manager that owns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Package {
    pub manager: Pm,
    /// What the manager's install command takes (`git`, `org.mozilla.firefox`, `code`).
    pub id: String,
    /// What the person calls it (the id for apt and pacman).
    pub name: String,
    pub version: Option<String>,
}

// ---- Parsers ---------------------------------------------------------------------------------

/// A name that is safe to hand to an install command and to show: no spaces, no option look-alikes.
fn plain_name(s: &str) -> bool {
    crate::host::safe_package_id(s)
}

/// `apt-mark showmanual`: one package name per line.
pub fn parse_apt_manual(out: &str) -> Vec<String> {
    out.lines().map(str::trim).filter(|l| plain_name(l)).map(String::from).collect()
}

/// `dpkg-query -W -f='${Package}\t${Version}\n'` (tab separated): package -> version.
pub fn parse_dpkg_versions(out: &str) -> HashMap<String, String> {
    out.lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(n, _)| plain_name(n.trim()))
        .map(|(n, v)| (n.trim().to_string(), v.trim().to_string()))
        .collect()
}

/// `pacman -Qqe`: explicitly installed packages, one name per line.
pub fn parse_pacman_qe(out: &str) -> Vec<String> {
    out.lines().map(str::trim).filter(|l| plain_name(l)).map(String::from).collect()
}

/// `flatpak list --app --columns=application,name,version` (tab separated, with or without a header).
pub fn parse_flatpak_list(out: &str) -> Vec<Package> {
    out.lines()
        .map(|l| l.split('\t').map(str::trim).collect::<Vec<_>>())
        .filter(|c| c.len() >= 2 && !c[0].eq_ignore_ascii_case("application id") && !c[0].eq_ignore_ascii_case("application"))
        .filter(|c| plain_name(c[0]) && c[0].contains('.'))
        .map(|c| Package {
            manager: Pm::Flatpak,
            id: c[0].to_string(),
            name: if c[1].is_empty() { c[0].to_string() } else { c[1].to_string() },
            version: c.get(2).filter(|v| !v.is_empty()).map(|v| v.to_string()),
        })
        .collect()
}

/// `snap list` (`Name Version Rev Tracking Publisher Notes`). Runtimes and bases (`core22`, `snapd`,
/// `gnome-42-2204`, anything noted `base` / `snapd`) are not apps and are left out.
pub fn parse_snap_list(out: &str) -> Vec<Package> {
    let mut lines = out.lines();
    if lines.clone().next().is_some_and(|h| h.trim_start().starts_with("Name")) {
        lines.next();
    }
    lines
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .filter(|c| c.len() >= 2 && plain_name(c[0]))
        .filter(|c| {
            let notes = c.get(5).copied().unwrap_or("");
            let runtime = notes.split(',').any(|n| matches!(n, "base" | "snapd"))
                || matches!(c[0], "core" | "snapd" | "bare" | "gtk-common-themes")
                || (c[0].starts_with("core") && c[0][4..].chars().all(|ch| ch.is_ascii_digit()))
                || (c[0].starts_with("gnome-") && c[0].chars().any(|ch| ch.is_ascii_digit()))
                || c[0].ends_with("-sdk");
            !runtime
        })
        .map(|c| Package { manager: Pm::Snap, id: c[0].to_string(), name: c[0].to_string(), version: Some(c[1].to_string()) })
        .collect()
}

// ---- Detection and scan ------------------------------------------------------------------------

/// The package managers whose `--version` answers, in the order apt, pacman, flatpak, snap.
pub fn detect_managers(run: &dyn CmdRunner) -> Vec<Pm> {
    [(Pm::Apt, "apt-mark"), (Pm::Pacman, "pacman"), (Pm::Flatpak, "flatpak"), (Pm::Snap, "snap")]
        .into_iter()
        .filter(|(_, tool)| run.run(tool, &["--version"]).is_some())
        .map(|(pm, _)| pm)
        .collect()
}

/// Every explicitly installed package of every manager that exists on this system.
pub fn scan_packages(run: &dyn CmdRunner) -> Vec<Package> {
    let mut out = Vec::new();
    for pm in detect_managers(run) {
        match pm {
            Pm::Apt => {
                let versions = run.run("dpkg-query", &["-W", "-f=${Package}\t${Version}\n"]).map(|o| parse_dpkg_versions(&o)).unwrap_or_default();
                for name in run.run("apt-mark", &["showmanual"]).map(|o| parse_apt_manual(&o)).unwrap_or_default() {
                    out.push(Package { manager: Pm::Apt, version: versions.get(&name).cloned(), id: name.clone(), name });
                }
            }
            Pm::Pacman => {
                for name in run.run("pacman", &["-Qqe"]).map(|o| parse_pacman_qe(&o)).unwrap_or_default() {
                    out.push(Package { manager: Pm::Pacman, id: name.clone(), name, version: None });
                }
            }
            Pm::Flatpak => out.extend(run.run("flatpak", &["list", "--app", "--columns=application,name,version"]).map(|o| parse_flatpak_list(&o)).unwrap_or_default()),
            Pm::Snap => out.extend(run.run("snap", &["list"]).map(|o| parse_snap_list(&o)).unwrap_or_default()),
            _ => {}
        }
    }
    out
}

pub fn source_of(pm: Pm) -> InstallSource {
    match pm {
        Pm::Apt => InstallSource::Apt,
        Pm::Pacman => InstallSource::Pacman,
        Pm::Flatpak => InstallSource::Flatpak,
        Pm::Snap => InstallSource::Snap,
        _ => InstallSource::Manual,
    }
}

/// The scan result in the shape the wizard already shows. These apps are reinstall-only: their
/// settings travel as configuration roots, not as per-app profile rules.
pub fn to_installed_apps(packages: &[Package]) -> Vec<InstalledApp> {
    let mut apps: Vec<InstalledApp> = packages
        .iter()
        .map(|p| InstalledApp {
            name: p.name.clone(),
            version: p.version.clone(),
            publisher: Some(format!("{:?}", p.manager).to_lowercase()),
            install_location: None,
            estimated_size_bytes: None,
            hive: RegistryHive::None,
            registry_key: p.id.clone(),
            winget_id: None,
            install_source: source_of(p.manager),
            scoop_id: None,
            choco_id: None,
            package_id: Some(p.id.clone()),
            profile_paths: Vec::new(),
        })
        .collect();
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

// ---- Configuration roots -----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RootKind {
    File,
    Dir,
}

/// A place worth backing up, found on this system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigRoot {
    pub label: String,
    pub path: PathBuf,
    pub kind: RootKind,
}

const DOTFILES: &[&str] = &[
    ".bashrc", ".bash_profile", ".bash_aliases", ".bash_logout", ".zshrc", ".zprofile", ".zshenv", ".profile",
    ".gitconfig", ".gitignore_global", ".vimrc", ".tmux.conf", ".inputrc", ".nanorc", ".editorconfig",
    ".xinitrc", ".Xresources", ".npmrc", ".wgetrc", ".curlrc",
];

/// Dot folders that hold real settings but live outside the XDG folders.
const DOTDIRS: &[&str] = &[".vim", ".ssh", ".gnupg"];

/// Absolute in the Unix sense, whatever the host (this code is tested on Windows too).
fn unix_absolute(p: &Path) -> bool {
    p.to_string_lossy().starts_with('/')
}

/// An XDG variable is only honored when it is an absolute path (the specification says so).
fn xdg_or(var: Option<&Path>, home: &Path, default: &str) -> PathBuf {
    match var {
        Some(p) if unix_absolute(p) => p.to_path_buf(),
        _ => home.join(default),
    }
}

/// `$XDG_CONFIG_HOME` (default `~/.config`), `$XDG_DATA_HOME` (default `~/.local/share`), the basic
/// dotfiles and a few dot folders; only what `exists` says is really there.
pub fn config_roots(home: &Path, xdg_config: Option<&Path>, xdg_data: Option<&Path>, exists: &dyn Fn(&Path, RootKind) -> bool) -> Vec<ConfigRoot> {
    let mut out = Vec::new();
    let mut add = |label: &str, path: PathBuf, kind: RootKind| {
        if exists(&path, kind) && !out.iter().any(|r: &ConfigRoot| r.path == path) {
            out.push(ConfigRoot { label: label.to_string(), path, kind });
        }
    };
    add("Settings (XDG config)", xdg_or(xdg_config, home, ".config"), RootKind::Dir);
    add("Application data (XDG data)", xdg_or(xdg_data, home, ".local/share"), RootKind::Dir);
    for d in DOTDIRS {
        add(d, home.join(d), RootKind::Dir);
    }
    for f in DOTFILES {
        add(f, home.join(f), RootKind::File);
    }
    out
}

/// [`config_roots`] for the running user, read from the environment and the real disk.
pub fn real_config_roots() -> Vec<ConfigRoot> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|h| unix_absolute(h)) else { return Vec::new() };
    let (cfg, data) = (std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from), std::env::var_os("XDG_DATA_HOME").map(PathBuf::from));
    config_roots(&home, cfg.as_deref(), data.as_deref(), &|p, k| match k {
        RootKind::Dir => p.is_dir(),
        RootKind::File => p.is_file(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[derive(Default)]
    struct Mock(HashMap<String, String>);

    impl Mock {
        fn with(mut self, cmd: &str, out: &str) -> Self {
            self.0.insert(cmd.into(), out.into());
            self
        }
    }

    impl CmdRunner for Mock {
        fn run(&self, program: &str, args: &[&str]) -> Option<String> {
            self.0.get(&format!("{program} {}", args.join(" "))).cloned()
        }
    }

    const SNAP_LIST: &str = "Name               Version        Rev    Tracking         Publisher     Notes\n\
core22             20240111       1033   latest/stable    canonical✓    base\n\
firefox            124.0.1-1      3836   latest/stable/…  mozilla✓      -\n\
gnome-42-2204      0+git.ff35a85  141    latest/stable/…  canonical✓    -\n\
snapd              2.61.2         21465  latest/stable    canonical✓    snapd\n\
code               1a5daa3a       159    latest/stable    vscode✓       classic\n\
bare               1.0            5      latest/stable    canonical✓    base\n";

    #[test]
    fn apt_pacman_and_dpkg_output_is_parsed_and_junk_lines_are_dropped() {
        assert_eq!(parse_apt_manual("git\nvim\n\n  curl  \n--option\nbad name\nlibc6:amd64\n"), ["git", "vim", "curl"]);
        assert_eq!(parse_pacman_qe("base\nlinux\nneovim\n\n-S\n"), ["base", "linux", "neovim"]);
        let v = parse_dpkg_versions("git\t1:2.43.0-1\nvim\t2:9.1\nnotab\n");
        assert_eq!((v["git"].as_str(), v["vim"].as_str(), v.len()), ("1:2.43.0-1", "2:9.1", 2));
    }

    #[test]
    fn flatpak_list_is_parsed_with_or_without_a_header() {
        let out = "Application ID\tName\tVersion\norg.mozilla.firefox\tFirefox\t124.0\norg.gimp.GIMP\tGIMP\t\nnotanid\tX\t1\n";
        let p = parse_flatpak_list(out);
        assert_eq!(p.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["org.mozilla.firefox", "org.gimp.GIMP"]);
        assert_eq!((p[0].name.as_str(), p[0].version.as_deref(), p[1].version.as_deref()), ("Firefox", Some("124.0"), None));
        assert!(p.iter().all(|p| p.manager == Pm::Flatpak));
        assert_eq!(parse_flatpak_list("org.a.B\tB\n").len(), 1);
        assert!(parse_flatpak_list("").is_empty());
    }

    #[test]
    fn snap_list_keeps_apps_and_drops_runtimes_and_bases() {
        let p = parse_snap_list(SNAP_LIST);
        assert_eq!(p.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["firefox", "code"]);
        assert_eq!(p[0].version.as_deref(), Some("124.0.1-1"));
        assert!(p.iter().all(|p| p.manager == Pm::Snap));
        assert!(parse_snap_list("Name Version Rev Tracking Publisher Notes\n").is_empty());
    }

    #[test]
    fn managers_are_detected_by_what_answers_and_listed_in_a_fixed_order() {
        let m = Mock::default().with("snap --version", "snap 2.61").with("apt-mark --version", "apt 2.7");
        assert_eq!(detect_managers(&m), [Pm::Apt, Pm::Snap]);
        assert!(detect_managers(&Mock::default()).is_empty());
    }

    #[test]
    fn a_full_scan_merges_every_manager_and_skips_the_missing_ones() {
        let m = Mock::default()
            .with("apt-mark --version", "apt 2.7")
            .with("dpkg-query -W -f=${Package}\t${Version}\n", "git\t2.43\nvim\t9.1\n")
            .with("apt-mark showmanual", "git\nvim\n")
            .with("flatpak --version", "Flatpak 1.14")
            .with("flatpak list --app --columns=application,name,version", "org.mozilla.firefox\tFirefox\t124\n")
            .with("snap --version", "snap 2.61")
            .with("snap list", SNAP_LIST);
        let pkgs = scan_packages(&m);
        let pairs: Vec<(Pm, &str)> = pkgs.iter().map(|p| (p.manager, p.id.as_str())).collect();
        assert_eq!(pairs, [(Pm::Apt, "git"), (Pm::Apt, "vim"), (Pm::Flatpak, "org.mozilla.firefox"), (Pm::Snap, "firefox"), (Pm::Snap, "code")]);
        assert_eq!(pkgs[0].version.as_deref(), Some("2.43"));

        // No pacman here: nothing of it appears and nothing fails.
        let apps = to_installed_apps(&pkgs);
        assert_eq!(apps.len(), 5);
        let fx = apps.iter().find(|a| a.install_source == InstallSource::Flatpak).unwrap();
        assert_eq!((fx.name.as_str(), fx.package_id.as_deref()), ("Firefox", Some("org.mozilla.firefox")));
        assert!(apps.iter().all(|a| a.profile_paths.is_empty() && a.winget_id.is_none()));
        assert!(apps.windows(2).all(|w| w[0].name.to_lowercase() <= w[1].name.to_lowercase()), "sorted by name");
    }

    #[test]
    fn config_roots_follow_xdg_variables_only_when_absolute_and_skip_what_is_missing() {
        let present: HashSet<&str> = ["/home/bob/.config", "/srv/data", "/home/bob/.bashrc", "/home/bob/.vimrc", "/home/bob/.ssh", "/home/bob/.zshrc"].into();
        let exists = |p: &Path, _k: RootKind| present.contains(p.to_string_lossy().replace('\\', "/").as_str());
        let home = Path::new("/home/bob");

        let roots = config_roots(home, None, Some(Path::new("/srv/data")), &exists);
        let paths: Vec<String> = roots.iter().map(|r| r.path.to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(paths, ["/home/bob/.config", "/srv/data", "/home/bob/.ssh", "/home/bob/.bashrc", "/home/bob/.zshrc", "/home/bob/.vimrc"]);
        assert_eq!(roots[0].kind, RootKind::Dir);
        assert_eq!(roots.last().unwrap().kind, RootKind::File);

        // A relative XDG value is ignored (defaults apply); `.local/share` is absent here, so no entry.
        let roots = config_roots(home, Some(Path::new("relative/cfg")), Some(Path::new("also/relative")), &exists);
        assert_eq!(roots[0].path, home.join(".config"));
        assert!(!roots.iter().any(|r| r.label.contains("data")));
    }
}
