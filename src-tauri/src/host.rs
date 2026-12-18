//! The real machine bindings for the headless restore: clock, network probe, package managers,
//! VS Code CLI, Linux ownership and permissions.
//!
//! **Nothing here is run by unit tests** (host safety rules). Commands are built as argument
//! lists (never a shell string) from ids that were validated first; the builders and parsers are
//! pure and tested, the `impl` blocks that spawn processes or open sockets are compile-checked only.

use std::cell::Cell;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::migrate::packages::{LinuxPm, Pm};
use crate::models::InstallStatus;
use crate::pipeline::{Clock, ExtensionInstaller, NetProbe, TargetFs};
use crate::restore::{Installer, hidden_command};

// ---- Clock and network ------------------------------------------------------------------------

pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        SystemClock { start: Instant::now() }
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    /// Sleeps in short slices so a cancel is noticed within a fraction of a second.
    fn sleep(&self, d: Duration, cancel: &AtomicBool) {
        let end = Instant::now() + d;
        while !cancel.load(Ordering::Relaxed) {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            std::thread::sleep(left.min(Duration::from_millis(200)));
        }
    }
}

/// Online = a TCP connection to a well-known public resolver succeeds (no data is sent).
pub struct TcpProbe;

const PROBE_TARGETS: [([u8; 4], u16); 3] = [([1, 1, 1, 1], 443), ([8, 8, 8, 8], 443), ([9, 9, 9, 9], 443)];
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

impl NetProbe for TcpProbe {
    fn online(&self) -> bool {
        PROBE_TARGETS.iter().any(|(ip, port)| TcpStream::connect_timeout(&SocketAddr::from((*ip, *port)), PROBE_TIMEOUT).is_ok())
    }
}

// ---- Process helper ---------------------------------------------------------------------------

/// Runs `program args` and returns (exit code, stdout + stderr).
fn run_command(program: &str, args: &[String], env: &[(&str, &str)]) -> (Option<i32>, String) {
    let mut cmd = hidden_command(program);
    cmd.args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    match cmd.output() {
        Ok(o) => (o.status.code(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)),
        Err(e) => (None, format!("could not start {program}: {e}")),
    }
}

fn last_line(output: &str) -> String {
    output.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("").chars().take(300).collect()
}

// ---- Linux package managers --------------------------------------------------------------------

/// Package ids end up on a command line, so only plain package-name characters pass.
pub fn safe_package_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with(['-', '.'])
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '_' | '-' | '@'))
}

/// The command that installs `ids` non-interactively with `pm` (`None` for managers this
/// installer does not drive, and for any unsafe id).
pub fn install_command(pm: Pm, ids: &[String]) -> Option<(&'static str, Vec<String>)> {
    if ids.is_empty() || !ids.iter().all(|i| safe_package_id(i)) {
        return None;
    }
    let (program, head): (&str, &[&str]) = match pm {
        Pm::Apt => ("apt-get", &["install", "-y"]),
        Pm::Dnf => ("dnf", &["install", "-y"]),
        Pm::Pacman => ("pacman", &["-S", "--noconfirm", "--needed"]),
        Pm::Flatpak => ("flatpak", &["install", "-y", "--noninteractive", "flathub"]),
        Pm::Snap => ("snap", &["install"]),
        Pm::Winget | Pm::Scoop | Pm::Choco => return None,
    };
    let mut args: Vec<String> = head.iter().map(|s| s.to_string()).collect();
    args.extend(ids.iter().cloned());
    Some((program, args))
}

/// Linux: native package manager of the running distribution plus Flatpak. Used by a first-boot
/// restore that runs as root. Batches go to one command each; a failed batch is retried one
/// package at a time by the pipeline, so one bad package never hides the others.
pub struct LinuxInstaller {
    native: Option<LinuxPm>,
    apt_updated: Cell<bool>,
}

impl LinuxInstaller {
    pub fn new(native: Option<LinuxPm>) -> Self {
        LinuxInstaller { native, apt_updated: Cell::new(false) }
    }
}

impl Installer for LinuxInstaller {
    fn version(&self) -> Result<String, String> {
        Ok(format!("{:?}", self.native))
    }

    fn install(&self, id: &str) -> (InstallStatus, String) {
        self.install_batch(Pm::Apt, &[id.to_string()]).remove(0)
    }

    fn max_batch(&self, pm: Pm) -> usize {
        if pm == Pm::Winget { 1 } else { 16 }
    }

    fn install_batch(&self, pm: Pm, ids: &[String]) -> Vec<(InstallStatus, String)> {
        let fail_all = |why: String| ids.iter().map(|_| (InstallStatus::Failed, why.clone())).collect();
        let Some((program, args)) = install_command(pm, ids) else {
            return fail_all(format!("{pm:?} packages cannot be installed here (or an id is not a plain package name)"));
        };
        if pm == Pm::Apt && !self.apt_updated.replace(true) {
            // A freshly installed system has no package lists yet.
            let _ = run_command("apt-get", &["update".to_string()], &[("DEBIAN_FRONTEND", "noninteractive")]);
        }
        let (code, output) = run_command(program, &args, &[("DEBIAN_FRONTEND", "noninteractive")]);
        if code == Some(0) {
            ids.iter().map(|_| (InstallStatus::Installed, last_line(&output))).collect()
        } else {
            fail_all(format!("{program} exited with {}: {}", code.map_or("no code".to_string(), |c| c.to_string()), last_line(&output)))
        }
    }
}

// ---- VS Code ------------------------------------------------------------------------------------

/// `code --install-extension <id> --force` (through `cmd /C` on Windows, where `code` is a .cmd file).
pub struct CodeCli;

pub fn classify_extension_output(code: Option<i32>, output: &str) -> (InstallStatus, String) {
    let lower = output.to_lowercase();
    match code {
        Some(0) if lower.contains("already installed") => (InstallStatus::AlreadyInstalled, last_line(output)),
        Some(0) => (InstallStatus::Installed, last_line(output)),
        _ => (InstallStatus::Failed, last_line(output)),
    }
}

impl ExtensionInstaller for CodeCli {
    fn install(&self, id: &str) -> (InstallStatus, String) {
        let args = match crate::migrate::extensions::install_args(id) {
            Ok(a) => a,
            Err(e) => return (InstallStatus::Failed, e),
        };
        let (program, full): (&str, Vec<String>) = if cfg!(windows) {
            ("cmd", ["/C".to_string(), "code".to_string()].into_iter().chain(args).collect())
        } else {
            ("code", args)
        };
        let (code, output) = run_command(program, &full, &[]);
        classify_extension_output(code, &output)
    }
}

// ---- Linux ownership -------------------------------------------------------------------------------

/// Folders between `home` (exclusive) and `target` (exclusive) that a restore running as root may have created.
pub fn folders_to_adopt(home: &Path, target: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = target.ancestors().skip(1).take_while(|a| *a != home && a.starts_with(home)).map(Path::to_path_buf).collect();
    out.reverse();
    out
}

/// Gives restored files to the target user (as `chown -h` on the paths) and tightens `~/.ssh`.
pub struct UnixFs {
    user: String,
}

impl UnixFs {
    pub fn new(user: &str) -> Self {
        UnixFs { user: user.to_string() }
    }

    fn run(&self, program: &str, args: &[&str], path: &Path) -> Result<(), String> {
        let mut full: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        full.push("--".into());
        full.extend(self.extra(program));
        full.push(path.to_string_lossy().into_owned());
        let (code, output) = run_command(program, &full, &[]);
        if code == Some(0) { Ok(()) } else { Err(format!("{program} {}: {}", path.display(), last_line(&output))) }
    }

    fn extra(&self, program: &str) -> Option<String> {
        (program == "chown").then(|| format!("{}:", self.user))
    }
}

impl TargetFs for UnixFs {
    fn adopt(&self, home: &Path, target: &Path) -> Result<(), String> {
        for folder in folders_to_adopt(home, target) {
            self.run("chown", &["-h"], &folder)?;
        }
        self.run("chown", &["-hR"], target)
    }

    fn secure_ssh(&self, dir: &Path) -> Result<(), String> {
        for entry in walkdir::WalkDir::new(dir).follow_links(false) {
            let entry = entry.map_err(|e| e.to_string())?;
            let mode = if entry.file_type().is_dir() { "700" } else { "600" };
            if entry.file_type().is_dir() || entry.file_type().is_file() {
                self.run("chmod", &[mode], entry.path())?;
            }
        }
        Ok(())
    }
}

// ---- Pure lookups (tested) ---------------------------------------------------------------------------

/// Home folder of a regular account (`uid >= 1000`) from `/etc/passwd` text. System accounts,
/// relative homes and `..` are refused: PRE restores into a person's home, nothing else.
pub fn home_from_passwd(passwd: &str, user: &str) -> Result<String, String> {
    let line = passwd.lines().find(|l| l.split(':').next() == Some(user)).ok_or_else(|| format!("there is no user {user:?} on this system"))?;
    let f: Vec<&str> = line.split(':').collect();
    let uid: u32 = f.get(2).and_then(|u| u.parse().ok()).ok_or("malformed passwd entry")?;
    let home = f.get(5).copied().unwrap_or("");
    if uid < 1000 {
        return Err(format!("{user:?} is a system account (uid {uid}); give the regular user that installed this system"));
    }
    if !home.starts_with('/') || home.split('/').any(|c| c == "..") || home == "/" {
        return Err(format!("{user:?} has an unusable home folder {home:?}"));
    }
    Ok(home.trim_end_matches('/').to_string())
}

/// The distribution's native package manager from `/etc/os-release` (`ID` and `ID_LIKE`).
pub fn detect_linux_pm(os_release: &str) -> Option<LinuxPm> {
    let value = |key: &str| {
        os_release.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(|v| v.trim().trim_matches(['"', '\'']).to_lowercase()).unwrap_or_default()
    };
    let ids = format!("{} {}", value("ID"), value("ID_LIKE"));
    let has = |names: &[&str]| ids.split_whitespace().any(|i| names.contains(&i));
    if has(&["debian", "ubuntu", "linuxmint", "pop", "raspbian"]) {
        Some(LinuxPm::Apt)
    } else if has(&["fedora", "rhel", "centos", "rocky", "almalinux"]) {
        Some(LinuxPm::Dnf)
    } else if has(&["arch", "manjaro", "endeavouros"]) {
        Some(LinuxPm::Pacman)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn install_commands_are_argument_lists_per_manager() {
        assert_eq!(install_command(Pm::Apt, &ids(&["git", "p7zip-full"])).unwrap(), ("apt-get", ids(&["install", "-y", "git", "p7zip-full"])));
        assert_eq!(install_command(Pm::Dnf, &ids(&["git"])).unwrap(), ("dnf", ids(&["install", "-y", "git"])));
        assert_eq!(install_command(Pm::Pacman, &ids(&["code"])).unwrap(), ("pacman", ids(&["-S", "--noconfirm", "--needed", "code"])));
        assert_eq!(
            install_command(Pm::Flatpak, &ids(&["com.visualstudio.code"])).unwrap(),
            ("flatpak", ids(&["install", "-y", "--noninteractive", "flathub", "com.visualstudio.code"]))
        );
        assert!(install_command(Pm::Winget, &ids(&["Git.Git"])).is_none());
        assert!(install_command(Pm::Apt, &[]).is_none());
    }

    #[test]
    fn unsafe_package_ids_never_reach_a_command_line() {
        for bad in ["--purge", "-y", "a b", "a;rm", "$(id)", "a\nb", "", ".hidden", "x|y", "a&b", "`id`"] {
            assert!(!safe_package_id(bad), "{bad:?}");
            assert!(install_command(Pm::Apt, &ids(&["git", bad])).is_none(), "{bad:?}");
        }
        for ok in ["git", "p7zip-full", "libstdc++6", "com.visualstudio.code", "python3.12", "node@20"] {
            assert!(safe_package_id(ok), "{ok}");
        }
    }

    #[test]
    fn passwd_lookup_accepts_regular_users_only() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\nbin:x:2:2:bin:/bin:/usr/sbin/nologin\nbob:x:1000:1000:Bob,,,:/home/bob:/bin/bash\nevil:x:1001:1001::/home/../root:/bin/sh\nrel:x:1002:1002::home/rel:/bin/sh\nnobody:x:65534:65534::/nonexistent:/usr/sbin/nologin\nbobby:x:1003:1003::/home/bobby/:/bin/sh\n";
        assert_eq!(home_from_passwd(passwd, "bob").unwrap(), "/home/bob");
        assert_eq!(home_from_passwd(passwd, "bobby").unwrap(), "/home/bobby");
        assert!(home_from_passwd(passwd, "root").unwrap_err().contains("system account"));
        assert!(home_from_passwd(passwd, "bin").unwrap_err().contains("system account"));
        assert!(home_from_passwd(passwd, "evil").unwrap_err().contains("unusable"));
        assert!(home_from_passwd(passwd, "rel").unwrap_err().contains("unusable"));
        assert!(home_from_passwd(passwd, "ghost").unwrap_err().contains("no user"));
        assert!(home_from_passwd(passwd, "bo").is_err(), "exact match only");
    }

    #[test]
    fn os_release_decides_the_native_package_manager() {
        let ubuntu = "NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\nVERSION_ID=\"24.04\"\n";
        assert_eq!(detect_linux_pm(ubuntu), Some(LinuxPm::Apt));
        assert_eq!(detect_linux_pm("ID=fedora\n"), Some(LinuxPm::Dnf));
        assert_eq!(detect_linux_pm("ID=nobara\nID_LIKE=\"rhel centos fedora\"\n"), Some(LinuxPm::Dnf));
        assert_eq!(detect_linux_pm("ID=endeavouros\nID_LIKE=arch\n"), Some(LinuxPm::Pacman));
        assert_eq!(detect_linux_pm("ID=nixos\n"), None);
        assert_eq!(detect_linux_pm(""), None);
    }

    #[test]
    fn extension_cli_output_is_classified() {
        assert_eq!(classify_extension_output(Some(0), "Installing extensions...\nExtension 'x.y' v1 was successfully installed.\n").0, InstallStatus::Installed);
        assert_eq!(classify_extension_output(Some(0), "Extension 'x.y' is already installed.").0, InstallStatus::AlreadyInstalled);
        let (status, detail) = classify_extension_output(Some(1), "Failed Installing Extensions: x.y\n");
        assert_eq!((status, detail.as_str()), (InstallStatus::Failed, "Failed Installing Extensions: x.y"));
        assert_eq!(classify_extension_output(None, "could not start cmd").0, InstallStatus::Failed);
    }

    #[test]
    fn only_folders_the_restore_created_below_home_are_adopted() {
        let home = Path::new("/home/bob");
        assert_eq!(
            folders_to_adopt(home, Path::new("/home/bob/.config/Code/User")),
            [PathBuf::from("/home/bob/.config"), PathBuf::from("/home/bob/.config/Code")]
        );
        assert!(folders_to_adopt(home, Path::new("/home/bob/.gitconfig")).is_empty());
        assert!(folders_to_adopt(home, Path::new("/etc/x/y")).is_empty(), "never anything outside the home");
        assert!(folders_to_adopt(home, home).is_empty());
    }

    #[test]
    fn the_linux_installer_refuses_what_it_cannot_run_safely() {
        let installer = LinuxInstaller::new(Some(LinuxPm::Apt));
        let r = installer.install_batch(Pm::Winget, &ids(&["Git.Git"]));
        assert_eq!(r[0].0, InstallStatus::Failed);
        let r = installer.install_batch(Pm::Apt, &ids(&["git", "--purge"]));
        assert!(r.iter().all(|(s, d)| *s == InstallStatus::Failed && d.contains("plain package name")), "{r:?}");
        assert_eq!((installer.max_batch(Pm::Apt), installer.max_batch(Pm::Winget)), (16, 1));
    }
}
