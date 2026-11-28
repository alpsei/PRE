//! Cross-OS config and dotfile path resolver (Windows <-> Linux).
//!
//! Only locations listed in [`RULES`] are translated; anything else is [`CrossOs::SkipCrossOs`]
//! rather than guessed, so Windows-only artifacts are never dumped into `~/.config/`:
//! * the Windows Registry (`HKLM\...`, `HKCU\...`) has no Linux equivalent;
//! * OS-specific binary or cache content (`.dll`, `.exe`, `.so`, `Cache`, `GPUCache`, ...);
//! * data that is encrypted with the Windows user key (browser cookies and saved logins,
//!   Chromium's `Local State`);
//! * folders that a rule marks as not portable (VS Code's installed extensions: PRE reinstalls
//!   them from an extension list instead, see `extensions.rs`).
//!
//! Many rules carry an allow-list ("only `settings.json`, `keybindings.json`, ..."). Directories
//! are migrated with an `only` filter that the restore applies to every archive entry via
//! [`entry_allowed`].
//!
//! Everything here is pure: environment values are passed in, nothing reads the machine.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Os {
    Windows,
    Linux,
}

/// One portable location. Templates use `/`; Windows ones start with `%APPDATA%`,
/// `%LOCALAPPDATA%` or `%USERPROFILE%`, Linux ones with `~`.
pub struct PathRule {
    pub id: &'static str,
    pub name: &'static str,
    pub windows: &'static str,
    pub linux: Option<&'static str>,
    /// Paths (relative to the root, `*` = any one component) that are migrated. Empty = all
    /// except OS-specific content.
    pub allow: &'static [&'static str],
    /// If set, this location is never migrated across operating systems (reason).
    pub cross_os_skip: Option<&'static str>,
    /// Flatpak application id, for the `~/.var/app/<id>/...` layout.
    pub flatpak: Option<&'static str>,
    pub note: Option<&'static str>,
    /// The user's own files (Documents, Pictures, ...): cache-like folder names are NOT dropped
    /// (CLAUDE.md failsafe rule). Only content that cannot work on the other OS is skipped,
    /// and every skip is reported with its reason.
    pub user_data: bool,
}

const fn rule(
    id: &'static str,
    name: &'static str,
    windows: &'static str,
    linux: Option<&'static str>,
    allow: &'static [&'static str],
) -> PathRule {
    PathRule { id, name, windows, linux, allow, cross_os_skip: None, flatpak: None, note: None, user_data: false }
}

const fn user_folder(id: &'static str, name: &'static str, windows: &'static str, linux: &'static str) -> PathRule {
    PathRule { user_data: true, ..rule(id, name, windows, Some(linux), &[]) }
}

pub static RULES: &[PathRule] = &[
    PathRule {
        flatpak: Some("com.visualstudio.code"),
        ..rule("vscode-user", "VS Code settings", "%APPDATA%/Code/User", Some("~/.config/Code/User"), &["settings.json", "keybindings.json", "snippets", "tasks.json"])
    },
    PathRule {
        cross_os_skip: Some("installed extensions contain OS-specific native code; PRE reinstalls them from the extension list"),
        ..rule("vscode-extensions", "VS Code extensions", "%USERPROFILE%/.vscode/extensions", Some("~/.vscode/extensions"), &[])
    },
    PathRule {
        note: Some("credential.helper and core.autocrlf are OS-specific; review them after the move"),
        ..rule("gitconfig", "Git config", "%USERPROFILE%/.gitconfig", Some("~/.gitconfig"), &[])
    },
    PathRule {
        note: Some("private keys must be restored with mode 700 on ~/.ssh and 600 on each key"),
        ..rule("ssh", "SSH keys and config", "%USERPROFILE%/.ssh", Some("~/.ssh"), &[])
    },
    PathRule {
        flatpak: Some("org.blender.Blender"),
        ..rule("blender", "Blender preferences", "%APPDATA%/Blender Foundation/Blender", Some("~/.config/blender"), &["*/config", "*/scripts"])
    },
    PathRule {
        flatpak: Some("com.obsproject.Studio"),
        note: Some("scene sources may reference Windows file paths; fix them after the move"),
        ..rule("obs", "OBS profiles and scenes", "%APPDATA%/obs-studio", Some("~/.config/obs-studio"), &["basic/profiles", "basic/scenes"])
    },
    PathRule {
        flatpak: Some("com.google.Chrome"),
        ..rule("chrome-bookmarks", "Chrome bookmarks", "%LOCALAPPDATA%/Google/Chrome/User Data/Default", Some("~/.config/google-chrome/Default"), &["Bookmarks"])
    },
    PathRule {
        flatpak: Some("com.microsoft.Edge"),
        ..rule("edge-bookmarks", "Edge bookmarks", "%LOCALAPPDATA%/Microsoft/Edge/User Data/Default", Some("~/.config/microsoft-edge/Default"), &["Bookmarks"])
    },
    PathRule {
        flatpak: Some("com.brave.Browser"),
        ..rule("brave-bookmarks", "Brave bookmarks", "%LOCALAPPDATA%/BraveSoftware/Brave-Browser/User Data/Default", Some("~/.config/BraveSoftware/Brave-Browser/Default"), &["Bookmarks"])
    },
    PathRule {
        note: Some("profile folders are copied next to your Firefox profiles; open about:profiles to switch to one"),
        ..rule("firefox-profiles", "Firefox bookmarks and style", "%APPDATA%/Mozilla/Firefox/Profiles", Some("~/.mozilla/firefox"), &["*/places.sqlite", "*/bookmarkbackups", "*/user.js", "*/chrome"])
    },
    PathRule {
        cross_os_skip: Some("profiles.ini holds OS-specific profile paths"),
        ..rule("firefox-profiles-ini", "Firefox profiles.ini", "%APPDATA%/Mozilla/Firefox/profiles.ini", Some("~/.mozilla/firefox/profiles.ini"), &[])
    },
    rule("jetbrains", "JetBrains IDE settings", "%APPDATA%/JetBrains", Some("~/.config/JetBrains"), &["*/options", "*/keymaps", "*/codestyles", "*/colors", "*/templates"]),
    rule("aseprite", "Aseprite settings", "%APPDATA%/Aseprite", Some("~/.config/aseprite"), &[]),
    rule("nvim", "Neovim config", "%LOCALAPPDATA%/nvim", Some("~/.config/nvim"), &[]),
    rule("minecraft", "Minecraft worlds and options", "%APPDATA%/.minecraft", Some("~/.minecraft"), &["saves", "options.txt", "servers.dat", "screenshots"]),
    rule("stardew-saves", "Stardew Valley saves", "%APPDATA%/StardewValley/Saves", Some("~/.config/StardewValley/Saves"), &[]),
    rule("terraria", "Terraria saves", "%USERPROFILE%/Documents/My Games/Terraria", Some("~/.local/share/Terraria"), &[]),
    PathRule {
        cross_os_skip: Some("on Linux, Windows game saves live inside a Proton prefix; use Steam Cloud or copy the save per game"),
        ..rule("my-games", "My Games saves", "%USERPROFILE%/Documents/My Games", None, &[])
    },
    PathRule {
        cross_os_skip: Some("Windows Terminal exists only on Windows"),
        ..rule("windows-terminal", "Windows Terminal settings", "%LOCALAPPDATA%/Packages/Microsoft.WindowsTerminal_8wekyb3d8bbwe/LocalState", None, &[])
    },
    PathRule {
        cross_os_skip: Some("PowerShell profiles are Windows scripts"),
        ..rule("powershell-profile", "PowerShell profile", "%USERPROFILE%/Documents/PowerShell", None, &[])
    },
    user_folder("documents", "Documents", "%USERPROFILE%/Documents", "~/Documents"),
    user_folder("pictures", "Pictures", "%USERPROFILE%/Pictures", "~/Pictures"),
    user_folder("music", "Music", "%USERPROFILE%/Music", "~/Music"),
    user_folder("videos", "Videos", "%USERPROFILE%/Videos", "~/Videos"),
    user_folder("downloads", "Downloads", "%USERPROFILE%/Downloads", "~/Downloads"),
    user_folder("desktop", "Desktop", "%USERPROFILE%/Desktop", "~/Desktop"),
];

// ---- What is OS-specific --------------------------------------------------------

/// Folder names (any depth) that hold caches or runtime data.
const SKIP_DIRS: &[&str] = &[
    "cache", "code cache", "gpucache", "dawncache", "shadercache", "grshadercache", "crashpad", "blob_storage",
    "cachestorage", "node_modules", "__pycache__", "temp", "tmp", "keyrings",
];

/// File names that cannot be used on the other OS, with the reason.
const SKIP_FILES: &[(&str, &str)] = &[
    ("desktop.ini", "Windows folder metadata"),
    ("thumbs.db", "Windows thumbnail cache"),
    ("local state", "encrypted with the Windows user key (DPAPI); unreadable on Linux"),
    ("cookies", "browser cookies are encrypted with the OS keystore"),
    ("login data", "saved logins are encrypted with the OS keystore"),
    ("login data for account", "saved logins are encrypted with the OS keystore"),
    ("web data", "autofill data is encrypted with the OS keystore"),
    ("ntuser.dat", "Windows registry hive"),
    ("usrclass.dat", "Windows registry hive"),
];

const SKIP_EXT_WINDOWS: &[&str] = &["dll", "exe", "pdb", "msi", "lnk", "sys", "ocx", "pyd", "node", "bat", "cmd", "ps1", "vbs", "ppk", "reg"];
const SKIP_EXT_LINUX: &[&str] = &["so", "appimage", "desktop", "deb", "rpm", "node", "sh", "pyd"];

/// Why `comps` (a path below a rule root, or below an item) should not cross to the other OS.
/// `check_dirs` is false for the user's own folders, whose folder names are never judged.
fn os_specific_reason(from: Os, comps: &[String], check_dirs: bool) -> Option<String> {
    for c in comps.iter().filter(|_| check_dirs) {
        let l = c.to_lowercase();
        if SKIP_DIRS.contains(&l.as_str()) {
            return Some(format!("\"{c}\" is a cache or OS-specific runtime folder"));
        }
    }
    let last = comps.last()?;
    let l = last.to_lowercase();
    if let Some((_, why)) = SKIP_FILES.iter().find(|(n, _)| *n == l) {
        return Some(format!("\"{last}\": {why}"));
    }
    let ext = l.rsplit_once('.').map(|(_, e)| e)?;
    let list = match from {
        Os::Windows => SKIP_EXT_WINDOWS,
        Os::Linux => SKIP_EXT_LINUX,
    };
    list.contains(&ext).then(|| format!("\"{last}\" is an OS-specific binary or script (.{ext})"))
}

/// `HKLM\...`, `HKCU\...`, `HKEY_...`, `Registry::...`, `reg:...`.
pub fn is_registry_path(s: &str) -> bool {
    let l = s.trim().to_ascii_lowercase();
    ["hkey_", "hklm", "hkcu", "hkcr", "hku", "hkcc", "registry::", "reg:"].iter().any(|p| l.starts_with(p))
}

// ---- Path plumbing ----------------------------------------------------------------

/// `/`-separated, no empty components, no trailing slash (a leading `/` is kept).
fn normalize(raw: &str) -> String {
    let s = raw.trim().replace('\\', "/");
    let rooted = s.starts_with('/');
    let joined = s.split('/').filter(|c| !c.is_empty()).collect::<Vec<_>>().join("/");
    if rooted { format!("/{joined}") } else { joined }
}

fn components(path: &str) -> Vec<&str> {
    path.split('/').collect()
}

fn eq_comp(a: &str, b: &str, case_insensitive: bool) -> bool {
    if case_insensitive { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// Components of `path` below `root`, if `root` is a prefix at a component boundary.
fn below(root: &str, path: &str, case_insensitive: bool) -> Option<Vec<String>> {
    let (r, p) = (components(root), components(path));
    (p.len() >= r.len() && r.iter().zip(&p).all(|(a, b)| eq_comp(a, b, case_insensitive)))
        .then(|| p[r.len()..].iter().map(|s| s.to_string()).collect())
}

fn root_of(rule: &PathRule, os: Os) -> Option<&'static str> {
    match os {
        Os::Windows => Some(rule.windows),
        Os::Linux => rule.linux,
    }
}

/// The most specific rule whose root contains `path`, with the components below that root.
fn find_rule(os: Os, path: &str) -> Option<(&'static PathRule, Vec<String>)> {
    RULES
        .iter()
        .filter_map(|r| {
            let root = root_of(r, os)?;
            below(root, path, os == Os::Windows).map(|rel| (r, rel, components(root).len()))
        })
        .max_by_key(|(_, _, depth)| *depth)
        .map(|(r, rel, _)| (r, rel))
}

fn safe_component(c: &str) -> bool {
    !c.is_empty() && c != "." && c != ".." && !c.contains([':', '\0', '*', '?', '"', '<', '>', '|'])
}

/// `*` in an allow pattern matches any single component; the rest compares case-insensitively.
fn pattern_matches(pat: &str, comp: &str) -> bool {
    pat == "*" || pat.eq_ignore_ascii_case(comp)
}

/// Filters `rel` through the rule's allow-list. `Ok(only)`: empty = everything below `rel`;
/// otherwise only these descendants (relative to `rel`) are migrated.
fn apply_allow(allow: &[&str], rel: &[String]) -> Result<Vec<String>, String> {
    if allow.is_empty() {
        return Ok(Vec::new());
    }
    let mut only = Vec::new();
    for pat in allow {
        let pc = components(pat);
        let n = pc.len().min(rel.len());
        if !(0..n).all(|i| pattern_matches(pc[i], &rel[i])) {
            continue;
        }
        if rel.len() >= pc.len() {
            return Ok(Vec::new()); // `rel` is inside an allowed path
        }
        only.push(pc[rel.len()..].join("/"));
    }
    if only.is_empty() {
        Err(format!("only {} are migrated between operating systems", allow.join(", ")))
    } else {
        Ok(only)
    }
}

/// Decides whether the archive entry `rel_in_item` (below a migrated item) may be written on the
/// other OS, given the item's `only` filter. `Err` carries the reason to show for a skipped entry.
pub fn entry_allowed(from: Os, user_data: bool, only: &[String], rel_in_item: &str) -> Result<(), String> {
    let comps: Vec<String> = normalize(rel_in_item).split('/').filter(|c| !c.is_empty()).map(String::from).collect();
    if comps.iter().any(|c| !safe_component(c)) || rel_in_item.trim_start().starts_with(['/', '\\']) {
        return Err("unsafe path".into());
    }
    if let Some(why) = os_specific_reason(from, &comps, !user_data) {
        return Err(why);
    }
    if only.is_empty() {
        return Ok(());
    }
    for pat in only {
        let pc = components(pat);
        let n = pc.len().min(comps.len());
        if (0..n).all(|i| pattern_matches(pc[i], &comps[i])) {
            return Ok(()); // inside an allowed path, or a folder leading to one
        }
    }
    Err("not part of what is migrated between operating systems".into())
}

// ---- Public translation ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum CrossOs {
    Migrate {
        /// Destination template on the target OS.
        target: String,
        /// Empty: everything below the item. Otherwise only these relative paths (see [`entry_allowed`]).
        only: Vec<String>,
        note: Option<String>,
        /// Pass to [`entry_allowed`]: the item is the user's own folder, not application data.
        user_data: bool,
    },
    SkipCrossOs { reason: String },
}

impl CrossOs {
    fn skip(reason: impl Into<String>) -> CrossOs {
        CrossOs::SkipCrossOs { reason: reason.into() }
    }

    pub fn is_skip(&self) -> bool {
        matches!(self, CrossOs::SkipCrossOs { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxFlavor {
    Native,
    /// `~/.var/app/<id>/{config,data}/...`
    Flatpak,
}

/// Translates a backup item's path template from one OS to the other (native Linux layout).
pub fn translate(from: Os, to: Os, template: &str) -> CrossOs {
    translate_with(from, to, template, LinuxFlavor::Native)
}

pub fn translate_with(from: Os, to: Os, template: &str, flavor: LinuxFlavor) -> CrossOs {
    if from == to {
        return CrossOs::Migrate { target: template.to_string(), only: Vec::new(), note: None, user_data: false };
    }
    if is_registry_path(template) {
        return CrossOs::skip("the Windows Registry has no Linux equivalent; registry settings are never migrated across operating systems");
    }
    let source = match from {
        Os::Linux => unflatpak(&normalize(template)),
        Os::Windows => normalize(template),
    };
    let Some((rule, rel)) = find_rule(from, &source) else {
        if let Some(migrate) = translate_ancestor(from, to, &source, flavor) {
            return migrate;
        }
        return CrossOs::skip("no known equivalent on the other operating system");
    };
    if let Some(reason) = rule.cross_os_skip {
        return CrossOs::skip(format!("{}: {reason}", rule.name));
    }
    let Some(to_root) = root_of(rule, to) else {
        return CrossOs::skip(format!("{}: no equivalent on this operating system", rule.name));
    };
    if rel.iter().any(|c| !safe_component(c)) {
        return CrossOs::skip("unsafe path");
    }
    if let Some(why) = os_specific_reason(from, &rel, !rule.user_data) {
        return CrossOs::skip(format!("{}: {why}", rule.name));
    }
    let only = match apply_allow(rule.allow, &rel) {
        Ok(only) => only,
        Err(why) => return CrossOs::skip(format!("{}: {why}", rule.name)),
    };

    let mut target = to_root.to_string();
    for c in &rel {
        target.push('/');
        target.push_str(c);
    }
    let mut note = rule.note.map(String::from);
    if to == Os::Linux && flavor == LinuxFlavor::Flatpak {
        match rule.flatpak {
            Some(id) => target = flatpak_layout(&target, id),
            None => {
                note.get_or_insert_with(|| "no Flatpak layout is known for this app; using the native one".into());
            }
        }
    }
    if to == Os::Windows {
        target = target.replace('/', "\\");
    }
    CrossOs::Migrate { target, only, note, user_data: rule.user_data }
}

/// A backup item can be the *parent* of a rule's root: Chrome's `User Data` folder contains the rule
/// root `User Data\Default`. When the leaf names line up on both systems (`Default` here and in
/// `~/.config/google-chrome/Default`), the parent maps to the matching parent and only the rule's
/// own allow-list below it is taken over (`Default/Bookmarks`).
fn translate_ancestor(from: Os, to: Os, source: &str, flavor: LinuxFlavor) -> Option<CrossOs> {
    let case_insensitive = |os: Os| os == Os::Windows;
    let src = components(source);
    for rule in RULES.iter().filter(|r| r.cross_os_skip.is_none()) {
        let (from_root, to_root) = (root_of(rule, from)?, root_of(rule, to)?);
        let (fr, tr) = (components(from_root), components(to_root));
        let proper_prefix = src.len() < fr.len() && src.iter().zip(&fr).all(|(a, b)| eq_comp(a, b, case_insensitive(from)));
        if !proper_prefix || src.iter().any(|c| !safe_component(c)) {
            continue;
        }
        let k = fr.len() - src.len();
        let (suffix_from, suffix_to) = (&fr[src.len()..], &tr[tr.len().checked_sub(k)?..]);
        if !suffix_from.iter().zip(suffix_to).all(|(a, b)| eq_comp(a, b, case_insensitive(from) && case_insensitive(to))) {
            continue;
        }
        let suffix = suffix_from.join("/");
        let only: Vec<String> = if rule.allow.is_empty() {
            vec![suffix]
        } else {
            rule.allow.iter().map(|a| format!("{suffix}/{a}")).collect()
        };
        let mut target = tr[..tr.len() - k].join("/");
        let note = rule.note.map(String::from);
        if to == Os::Linux && flavor == LinuxFlavor::Flatpak {
            if let Some(id) = rule.flatpak {
                target = flatpak_layout(&target, id);
            }
        }
        if to == Os::Windows {
            target = target.replace('/', "\\");
        }
        return Some(CrossOs::Migrate { target, only, note, user_data: false });
    }
    None
}

/// `~/.config/x` -> `~/.var/app/<id>/config/x`, `~/.local/share/x` -> `~/.var/app/<id>/data/x`.
fn flatpak_layout(target: &str, id: &str) -> String {
    if let Some(rest) = target.strip_prefix("~/.config/") {
        format!("~/.var/app/{id}/config/{rest}")
    } else if let Some(rest) = target.strip_prefix("~/.local/share/") {
        format!("~/.var/app/{id}/data/{rest}")
    } else {
        target.to_string()
    }
}

/// The inverse of [`flatpak_layout`], so a Flatpak install's backup is understood too.
fn unflatpak(path: &str) -> String {
    let parts = components(path);
    if parts.len() >= 6 && parts[0] == "~" && parts[1] == ".var" && parts[2] == "app" {
        let rest = parts[5..].join("/");
        match parts[4] {
            "config" => return format!("~/.config/{rest}"),
            "data" => return format!("~/.local/share/{rest}"),
            _ => {}
        }
    }
    path.to_string()
}

// ---- Absolute paths <-> templates ----------------------------------------------------

/// `C:\Users\me\AppData\Roaming\x` -> `%APPDATA%\x` (also Local and the profile root), given the
/// profile folder recorded at backup time. `None` for paths outside the profile.
pub fn windows_to_template(path: &str, user_profile: &str) -> Option<String> {
    let (p, profile) = (normalize(path), normalize(user_profile));
    for (suffix, var) in [("/AppData/Roaming", "%APPDATA%"), ("/AppData/Local", "%LOCALAPPDATA%"), ("", "%USERPROFILE%")] {
        if let Some(rel) = below(&format!("{profile}{suffix}"), &p, true) {
            let mut out = var.to_string();
            for c in rel {
                out.push('\\');
                out.push_str(&c);
            }
            return Some(out);
        }
    }
    None
}

/// `/home/me/.config/x` -> `~/.config/x`.
pub fn linux_to_template(path: &str, home: &str) -> Option<String> {
    let (p, h) = (normalize(path), normalize(home));
    below(&h, &p, false).map(|rel| rel.iter().fold("~".to_string(), |acc, c| format!("{acc}/{c}")))
}

/// Folders the Windows variables stand for on the machine being restored.
#[derive(Debug, Clone)]
pub struct WindowsEnv {
    pub appdata: String,
    pub localappdata: String,
    pub userprofile: String,
}

pub fn expand_windows(template: &str, env: &WindowsEnv) -> Result<String, String> {
    let t = template.trim();
    for (var, value) in [("%APPDATA%", &env.appdata), ("%LOCALAPPDATA%", &env.localappdata), ("%USERPROFILE%", &env.userprofile)] {
        if t.get(..var.len()).is_some_and(|head| head.eq_ignore_ascii_case(var)) {
            let rest = &t[var.len()..];
            if !rest.is_empty() && !rest.starts_with(['\\', '/']) {
                break;
            }
            let comps: Vec<&str> = rest.split(['\\', '/']).filter(|c| !c.is_empty()).collect();
            if comps.iter().any(|c| *c == ".." || *c == ".") {
                return Err(format!("unsafe path {template:?}"));
            }
            let base = value.trim_end_matches(['\\', '/']);
            return Ok(comps.iter().fold(base.to_string(), |acc, c| format!("{acc}\\{c}")));
        }
    }
    Err(format!("unsupported Windows path template {template:?}"))
}

pub fn expand_linux(template: &str, home: &str) -> Result<String, String> {
    let rest = if template == "~" { "" } else { template.strip_prefix("~/").ok_or_else(|| format!("unsupported Linux path template {template:?}"))? };
    if rest.split('/').any(|c| c == ".." || c == ".") {
        return Err(format!("unsafe path {template:?}"));
    }
    let home = home.trim_end_matches('/');
    Ok(if rest.is_empty() { home.to_string() } else { format!("{home}/{rest}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn migrate(from: Os, to: Os, t: &str) -> (String, Vec<String>) {
        match translate(from, to, t) {
            CrossOs::Migrate { target, only, .. } => (target, only),
            CrossOs::SkipCrossOs { reason } => panic!("{t} should migrate, but: {reason}"),
        }
    }

    fn skipped(from: Os, to: Os, t: &str) -> String {
        match translate(from, to, t) {
            CrossOs::SkipCrossOs { reason } => reason,
            m => panic!("{t} should be skipped, got {m:?}"),
        }
    }

    use Os::{Linux, Windows};

    #[test]
    fn rule_table_is_consistent() {
        let mut ids = std::collections::HashSet::new();
        let (mut win, mut lin) = (std::collections::HashSet::new(), std::collections::HashSet::new());
        for r in RULES {
            assert!(ids.insert(r.id), "duplicate id {}", r.id);
            assert!(win.insert(r.windows.to_lowercase()), "duplicate windows root {}", r.windows);
            assert!(r.windows.starts_with("%APPDATA%/") || r.windows.starts_with("%LOCALAPPDATA%/") || r.windows.starts_with("%USERPROFILE%/"), "{}", r.windows);
            if let Some(l) = r.linux {
                assert!(l.starts_with("~/") && lin.insert(l), "bad or duplicate linux root {l}");
            }
            assert!(!r.windows.contains('\\') && !r.windows.ends_with('/'));
        }
        assert!(RULES.len() >= 24);
    }

    #[test]
    fn vscode_settings_keybindings_and_snippets_move_but_not_machine_state() {
        let (t, only) = migrate(Windows, Linux, r"%APPDATA%\Code\User\settings.json");
        assert_eq!((t.as_str(), only.is_empty()), ("~/.config/Code/User/settings.json", true));
        assert_eq!(migrate(Windows, Linux, r"%APPDATA%\Code\User\keybindings.json").0, "~/.config/Code/User/keybindings.json");
        assert_eq!(migrate(Windows, Linux, r"%APPDATA%\Code\User\snippets\rust.json").0, "~/.config/Code/User/snippets/rust.json");
        assert!(skipped(Windows, Linux, r"%APPDATA%\Code\User\globalStorage\state.vscdb").contains("only settings.json"));
        assert!(skipped(Windows, Linux, r"%APPDATA%\Code\User\workspaceStorage").contains("VS Code settings"));

        // The whole folder: migrated with an allow-list for the entries inside.
        let (t, only) = migrate(Windows, Linux, r"%APPDATA%\Code\User");
        assert_eq!(t, "~/.config/Code/User");
        assert_eq!(only, ["settings.json", "keybindings.json", "snippets", "tasks.json"]);
        // ... and back.
        assert_eq!(migrate(Linux, Windows, "~/.config/Code/User/settings.json").0, r"%APPDATA%\Code\User\settings.json");
    }

    #[test]
    fn entry_filter_applies_the_allow_list_and_os_rules_to_archive_entries() {
        let (_, only) = migrate(Windows, Linux, r"%APPDATA%\Code\User");
        for ok in ["settings.json", "keybindings.json", "snippets", "snippets/rust.json", "tasks.json"] {
            assert!(entry_allowed(Windows, false, &only, ok).is_ok(), "{ok}");
        }
        for (bad, why) in [
            ("globalStorage/state.vscdb", "not part of"),
            ("History/x/entry.json", "not part of"),
            ("snippets/helper.dll", "OS-specific binary"),
            ("snippets/Cache/x", "cache"),
            ("../escape", "unsafe"),
            ("snippets/a:b", "unsafe"),
            ("/abs", "unsafe"),
        ] {
            let err = entry_allowed(Windows, false, &only, bad).unwrap_err();
            assert!(err.contains(why), "{bad}: {err}");
        }
        // An empty filter still rejects OS-specific content.
        assert!(entry_allowed(Windows, false, &[], "plugins/tool.exe").is_err());
        assert!(entry_allowed(Windows, false, &[], "notes/readme.md").is_ok());
        assert!(entry_allowed(Linux, false, &[], "lib/helper.so").is_err());
    }

    #[test]
    fn the_users_own_folders_are_never_thinned_by_cache_style_folder_names() {
        // App data: Cache/Temp/node_modules are dropped. User data: kept (failsafe rule).
        assert!(entry_allowed(Windows, false, &[], "x/Temp/a.txt").is_err());
        assert!(entry_allowed(Windows, true, &[], "x/Temp/a.txt").is_ok());
        assert!(entry_allowed(Windows, true, &[], "proj/node_modules/pkg/index.js").is_ok());
        assert!(matches!(translate(Windows, Linux, r"%USERPROFILE%\Documents\proj\node_modules"), CrossOs::Migrate { user_data: true, .. }));
        assert!(matches!(translate(Windows, Linux, r"%USERPROFILE%\Documents\Temp\notes.txt"), CrossOs::Migrate { .. }));
        // ... but a Windows binary or metadata file cannot work on Linux and is reported as skipped.
        assert!(translate(Windows, Linux, r"%USERPROFILE%\Documents\setup.exe").is_skip());
        assert!(entry_allowed(Windows, true, &[], "setup.exe").is_err());
        // App rules do not carry the flag.
        assert!(matches!(translate(Windows, Linux, r"%APPDATA%\Aseprite\aseprite.ini"), CrossOs::Migrate { user_data: false, .. }));
    }

    #[test]
    fn vscode_extensions_folder_is_never_migrated_across_operating_systems() {
        let why = skipped(Windows, Linux, r"%USERPROFILE%\.vscode\extensions");
        assert!(why.contains("native code") && why.contains("extension list"), "{why}");
        assert!(skipped(Linux, Windows, "~/.vscode/extensions/ms-python.python-1.0/x").contains("native code"));
        // Same OS: untouched.
        assert!(matches!(translate(Windows, Windows, r"%USERPROFILE%\.vscode\extensions"), CrossOs::Migrate { .. }));
    }

    #[test]
    fn git_and_ssh_dotfiles_map_to_the_home_directory() {
        assert_eq!(migrate(Windows, Linux, r"%USERPROFILE%\.gitconfig").0, "~/.gitconfig");
        assert_eq!(migrate(Linux, Windows, "~/.gitconfig").0, r"%USERPROFILE%\.gitconfig");
        assert_eq!(migrate(Windows, Linux, r"%USERPROFILE%\.ssh\id_ed25519").0, "~/.ssh/id_ed25519");
        assert_eq!(migrate(Windows, Linux, r"%USERPROFILE%\.ssh\config").0, "~/.ssh/config");
        match translate(Windows, Linux, r"%USERPROFILE%\.ssh") {
            CrossOs::Migrate { note, .. } => assert!(note.unwrap().contains("600")),
            m => panic!("{m:?}"),
        }
        assert!(skipped(Windows, Linux, r"%USERPROFILE%\.ssh\id_rsa.ppk").contains("OS-specific"));
    }

    #[test]
    fn blender_and_obs_move_only_user_content() {
        assert_eq!(
            migrate(Windows, Linux, r"%APPDATA%\Blender Foundation\Blender\4.2\config\userpref.blend").0,
            "~/.config/blender/4.2/config/userpref.blend"
        );
        assert_eq!(migrate(Windows, Linux, r"%APPDATA%\Blender Foundation\Blender\4.2\scripts\addons\a.py").0, "~/.config/blender/4.2/scripts/addons/a.py");
        assert!(skipped(Windows, Linux, r"%APPDATA%\Blender Foundation\Blender\4.2\datafiles\x").contains("only */config"));
        assert!(skipped(Windows, Linux, r"%APPDATA%\Blender Foundation\Blender\4.2\scripts\addons\native.pyd").contains("OS-specific"));
        // The version folder: only its config/scripts children.
        let (t, only) = migrate(Windows, Linux, r"%APPDATA%\Blender Foundation\Blender\4.2");
        assert_eq!((t.as_str(), only), ("~/.config/blender/4.2", vec!["config".to_string(), "scripts".to_string()]));

        assert_eq!(migrate(Windows, Linux, r"%APPDATA%\obs-studio\basic\profiles\Untitled\basic.ini").0, "~/.config/obs-studio/basic/profiles/Untitled/basic.ini");
        assert_eq!(migrate(Windows, Linux, r"%APPDATA%\obs-studio\basic\scenes\Main.json").0, "~/.config/obs-studio/basic/scenes/Main.json");
        assert!(skipped(Windows, Linux, r"%APPDATA%\obs-studio\plugins\obs-websocket\bin\64bit\x.dll").contains("OBS profiles and scenes"));
        assert!(skipped(Windows, Linux, r"%APPDATA%\obs-studio\logs\2026.txt").contains("only basic/profiles"));
    }

    #[test]
    fn browser_bookmarks_move_but_encrypted_state_does_not() {
        let chrome = r"%LOCALAPPDATA%\Google\Chrome\User Data\Default";
        assert_eq!(migrate(Windows, Linux, &format!(r"{chrome}\Bookmarks")).0, "~/.config/google-chrome/Default/Bookmarks");
        for secret in ["Login Data", "Cookies", "Web Data"] {
            let why = skipped(Windows, Linux, &format!(r"{chrome}\{secret}"));
            assert!(why.contains("encrypted") || why.contains("only Bookmarks"), "{secret}: {why}");
        }
        // Even with an empty allow-list elsewhere, the DPAPI-protected names are refused.
        assert!(entry_allowed(Windows, false, &[], "Local State").unwrap_err().contains("DPAPI"));
        assert!(entry_allowed(Windows, false, &[], "Default/Cookies").unwrap_err().contains("encrypted"));
        assert!(entry_allowed(Windows, false, &[], "Default/Cache/data_0").is_err());

        assert_eq!(migrate(Windows, Linux, r"%LOCALAPPDATA%\Microsoft\Edge\User Data\Default\Bookmarks").0, "~/.config/microsoft-edge/Default/Bookmarks");
        assert_eq!(migrate(Linux, Windows, "~/.config/BraveSoftware/Brave-Browser/Default/Bookmarks").0, r"%LOCALAPPDATA%\BraveSoftware\Brave-Browser\User Data\Default\Bookmarks");

        assert_eq!(migrate(Windows, Linux, r"%APPDATA%\Mozilla\Firefox\Profiles\ab12.default-release\places.sqlite").0, "~/.mozilla/firefox/ab12.default-release/places.sqlite");
        assert!(skipped(Windows, Linux, r"%APPDATA%\Mozilla\Firefox\profiles.ini").contains("profiles.ini"));
        assert!(skipped(Windows, Linux, r"%APPDATA%\Mozilla\Firefox\Profiles\ab12.default-release\key4.db").contains("only"));
        let (_, only) = migrate(Windows, Linux, r"%APPDATA%\Mozilla\Firefox\Profiles\ab12.default-release");
        assert!(only.contains(&"places.sqlite".to_string()) && only.contains(&"chrome".to_string()));
    }

    #[test]
    fn a_profile_folder_that_contains_a_rule_root_maps_to_its_counterpart() {
        // Chrome's whole `User Data` folder is what gets backed up; only the bookmarks cross over.
        for (win, lin) in [
            (r"%LOCALAPPDATA%\Google\Chrome\User Data", "~/.config/google-chrome"),
            (r"%LOCALAPPDATA%\Microsoft\Edge\User Data", "~/.config/microsoft-edge"),
            (r"%LOCALAPPDATA%\BraveSoftware\Brave-Browser\User Data", "~/.config/BraveSoftware/Brave-Browser"),
        ] {
            let (target, only) = migrate(Windows, Linux, win);
            assert_eq!((target.as_str(), only), (lin, vec!["Default/Bookmarks".to_string()]), "{win}");
        }
        // The archive entries below it are filtered by that allow-list and the OS rules.
        let (_, only) = migrate(Windows, Linux, r"%LOCALAPPDATA%\Google\Chrome\User Data");
        for ok in ["Default", "Default/Bookmarks"] {
            assert!(entry_allowed(Windows, false, &only, ok).is_ok(), "{ok}");
        }
        for bad in ["Local State", "Default/Cookies", "Default/Login Data", "Default/Cache/data_0", "Default/History", "Profile 1/Bookmarks"] {
            assert!(entry_allowed(Windows, false, &only, bad).is_err(), "{bad}");
        }
        // ... and back to Windows, where the Chromium layout adds `User Data`.
        assert_eq!(migrate(Linux, Windows, "~/.config/google-chrome/Default/Bookmarks").0, r"%LOCALAPPDATA%\Google\Chrome\User Data\Default\Bookmarks");
        // The Flatpak layout applies to the parent too.
        match translate_with(Windows, Linux, r"%LOCALAPPDATA%\Google\Chrome\User Data", LinuxFlavor::Flatpak) {
            CrossOs::Migrate { target, .. } => assert_eq!(target, "~/.var/app/com.google.Chrome/config/google-chrome"),
            m => panic!("{m:?}"),
        }
        // Parents whose leaf names do not line up, or that sit above no rule, are still skipped honestly.
        assert!(skipped(Windows, Linux, r"%APPDATA%\Mozilla\Firefox").contains("no known equivalent"));
        assert!(skipped(Windows, Linux, r"%LOCALAPPDATA%\Google").contains("no known equivalent"));
        assert!(translate(Windows, Linux, r"%LOCALAPPDATA%\Google\..\Chrome\User Data").is_skip(), "traversal never survives");
    }

    #[test]
    fn game_saves_follow_the_linux_layout_or_are_explained() {
        assert_eq!(migrate(Windows, Linux, r"%APPDATA%\StardewValley\Saves\Farm_123").0, "~/.config/StardewValley/Saves/Farm_123");
        assert_eq!(migrate(Windows, Linux, r"%USERPROFILE%\Documents\My Games\Terraria\Players\a.plr").0, "~/.local/share/Terraria/Players/a.plr");
        assert_eq!(migrate(Linux, Windows, "~/.local/share/Terraria").0, r"%USERPROFILE%\Documents\My Games\Terraria");
        assert_eq!(migrate(Windows, Linux, r"%APPDATA%\.minecraft\saves\World1\level.dat").0, "~/.minecraft/saves/World1/level.dat");
        assert!(skipped(Windows, Linux, r"%APPDATA%\.minecraft\versions\1.20\1.20.jar").contains("only saves"));
        let why = skipped(Windows, Linux, r"%USERPROFILE%\Documents\My Games\Some Game\save1.sav");
        assert!(why.contains("Proton"), "{why}");
    }

    #[test]
    fn registry_entries_are_always_skipped_across_operating_systems() {
        for key in [
            r"HKEY_CURRENT_USER\Software\Foo",
            r"HKCU\Software\Foo",
            r"hklm\SOFTWARE\Microsoft\Windows\CurrentVersion\Run",
            "Registry::HKEY_CLASSES_ROOT\\.txt",
            "reg:HKCU/Software/Foo",
            "  HKU\\.DEFAULT",
        ] {
            assert!(skipped(Windows, Linux, key).contains("Registry"), "{key}");
            assert!(translate(Windows, Linux, key).is_skip());
        }
        // Not mistaken for a path, and not touched on the same OS.
        assert!(matches!(translate(Windows, Windows, r"HKCU\Software\Foo"), CrossOs::Migrate { .. }));
        assert!(!is_registry_path(r"%APPDATA%\hkcu"));
    }

    #[test]
    fn unknown_locations_are_skipped_not_guessed() {
        let why = skipped(Windows, Linux, r"%APPDATA%\SomeUnknownApp\config.ini");
        assert!(why.contains("no known equivalent"));
        assert!(translate(Windows, Linux, r"C:\Users\x\Documents").is_skip());
        assert!(translate(Linux, Windows, "~/.config/mystery/x").is_skip());
        // Windows-only apps have no Linux target.
        assert!(skipped(Windows, Linux, r"%LOCALAPPDATA%\Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json").contains("only on Windows"));
        assert!(skipped(Windows, Linux, r"%USERPROFILE%\Documents\PowerShell\profile.ps1").contains("Windows scripts"));
    }

    #[test]
    fn user_folders_map_and_drop_windows_metadata() {
        assert_eq!(migrate(Windows, Linux, r"%USERPROFILE%\Documents\thesis\ch1.docx").0, "~/Documents/thesis/ch1.docx");
        assert_eq!(migrate(Linux, Windows, "~/Pictures/trip").0, r"%USERPROFILE%\Pictures\trip");
        assert!(translate(Windows, Linux, r"%USERPROFILE%\Documents\desktop.ini").is_skip());
        assert!(translate(Windows, Linux, r"%USERPROFILE%\Desktop\Game.lnk").is_skip());
        assert!(translate(Windows, Linux, r"%USERPROFILE%\Pictures\Thumbs.db").is_skip());
        assert!(translate(Linux, Windows, "~/Downloads/tool.AppImage").is_skip());
        assert!(translate(Linux, Windows, "~/Downloads/lib.so").is_skip());
    }

    #[test]
    fn matching_ignores_case_and_slash_style_on_windows_but_not_on_linux() {
        assert_eq!(migrate(Windows, Linux, "%appdata%/code/user/settings.json").0, "~/.config/Code/User/settings.json");
        assert_eq!(migrate(Windows, Linux, r"%AppData%\\Code\User\\settings.json").0, "~/.config/Code/User/settings.json");
        // Linux paths are case-sensitive: `code/user` is a different folder from `Code/User`.
        assert!(translate(Linux, Windows, "~/.config/code/user/settings.json").is_skip());
    }

    #[test]
    fn path_traversal_never_survives_translation() {
        for bad in [r"%APPDATA%\Code\User\..\..\..\Windows\x", r"%APPDATA%\Code\User\a:b", r"%USERPROFILE%\Documents\..\.ssh\id"] {
            assert!(translate(Windows, Linux, bad).is_skip(), "{bad}");
        }
        assert!(translate(Linux, Windows, "~/.ssh/../../etc/passwd").is_skip());
    }

    #[test]
    fn flatpak_installs_use_the_var_app_layout_in_both_directions() {
        let t = translate_with(Windows, Linux, r"%APPDATA%\Code\User\settings.json", LinuxFlavor::Flatpak);
        assert_eq!(
            t,
            CrossOs::Migrate { target: "~/.var/app/com.visualstudio.code/config/Code/User/settings.json".into(), only: vec![], note: None, user_data: false }
        );
        match translate_with(Windows, Linux, r"%APPDATA%\obs-studio\basic\scenes\Main.json", LinuxFlavor::Flatpak) {
            CrossOs::Migrate { target, .. } => assert_eq!(target, "~/.var/app/com.obsproject.Studio/config/obs-studio/basic/scenes/Main.json"),
            m => panic!("{m:?}"),
        }
        // Paths outside config/data are left alone, and apps without a known id say so.
        match translate_with(Windows, Linux, r"%USERPROFILE%\.gitconfig", LinuxFlavor::Flatpak) {
            CrossOs::Migrate { target, note, .. } => assert_eq!((target.as_str(), note.is_some()), ("~/.gitconfig", true)),
            m => panic!("{m:?}"),
        }
        // A Flatpak VS Code backup translates back to the Windows location.
        assert_eq!(
            migrate(Linux, Windows, "~/.var/app/com.visualstudio.code/config/Code/User/settings.json").0,
            r"%APPDATA%\Code\User\settings.json"
        );
        assert_eq!(unflatpak("~/.var/app/org.blender.Blender/data/x/y"), "~/.local/share/x/y");
        assert_eq!(unflatpak("~/.config/x"), "~/.config/x");
    }

    #[test]
    fn absolute_paths_become_templates_and_templates_expand() {
        let profile = r"C:\Users\Alper";
        assert_eq!(windows_to_template(r"C:\Users\Alper\AppData\Roaming\Code\User", profile).unwrap(), r"%APPDATA%\Code\User");
        assert_eq!(windows_to_template(r"c:\users\alper\appdata\local\nvim", profile).unwrap(), r"%LOCALAPPDATA%\nvim");
        assert_eq!(windows_to_template(r"C:\Users\Alper\Documents\x", profile).unwrap(), r"%USERPROFILE%\Documents\x");
        assert_eq!(windows_to_template(r"D:\data", profile), None);
        assert_eq!(windows_to_template(r"C:\Users\AlperX\Documents", profile), None);
        assert_eq!(linux_to_template("/home/alper/.config/nvim", "/home/alper/").unwrap(), "~/.config/nvim");
        assert_eq!(linux_to_template("/home/alperx/.config", "/home/alper"), None);

        let env = WindowsEnv { appdata: r"C:\Users\New\AppData\Roaming".into(), localappdata: r"C:\Users\New\AppData\Local".into(), userprofile: r"C:\Users\New\".into() };
        assert_eq!(expand_windows(r"%APPDATA%\Code\User", &env).unwrap(), r"C:\Users\New\AppData\Roaming\Code\User");
        assert_eq!(expand_windows("%userprofile%", &env).unwrap(), r"C:\Users\New");
        assert!(expand_windows(r"%APPDATA%\..\x", &env).is_err());
        assert!(expand_windows(r"%APPDATAX%\x", &env).is_err());
        assert!(expand_windows(r"%ProgramFiles%\x", &env).is_err());
        assert_eq!(expand_linux("~/.config/nvim", "/home/alper/").unwrap(), "/home/alper/.config/nvim");
        assert_eq!(expand_linux("~", "/home/alper").unwrap(), "/home/alper");
        assert!(expand_linux("~/../etc", "/home/alper").is_err());
        assert!(expand_linux("/etc/passwd", "/home/alper").is_err());
    }
}
