//! Canonical package map between Windows (`winget`) and Linux (`apt`, `dnf`, `pacman`, `flatpak`).
//!
//! The default map is embedded (`packages_map.json`); a bundle may carry an override file that
//! replaces or extends it. Every lookup is classified so the UI can show apps that do not transfer
//! natively instead of silently dropping them:
//! * [`Class::ExactMatch`]: the same app has a package for the target;
//! * [`Class::AlternativeAvailable`]: no package, but a substitute exists (Flatpak, native
//!   alternative, web app, Wine);
//! * [`Class::OsExclusive`]: nothing sensible exists (or the app is not in the map).
//!
//! All ids end up in package-manager command lines, so they are validated when the map is loaded.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

const EMBEDDED: &str = include_str!("packages_map.json");
pub const OVERRIDE_FILE: &str = "packages_map.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    ExactMatch,
    AlternativeAvailable,
    OsExclusive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pm {
    Winget,
    Apt,
    Dnf,
    Pacman,
    Flatpak,
    /// Windows only; used by the fallback chain (ADL-0015), never in `packages_map.json`.
    Scoop,
    Choco,
    /// Linux Snap packages (scanned and restored on Linux; never in `packages_map.json`).
    Snap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AltKind {
    Apt,
    Dnf,
    Pacman,
    Flatpak,
    Winget,
    Web,
    Wine,
}

impl AltKind {
    fn is_package(self) -> bool {
        !matches!(self, AltKind::Web | AltKind::Wine)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Alt {
    pub kind: AltKind,
    /// A package id for package kinds; a URL or a short instruction for `web` / `wine`.
    pub target: String,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageRecord {
    pub name: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub winget: Option<String>,
    /// Other winget ids that mean the same app (for example other Python versions).
    #[serde(default)]
    pub winget_aliases: Vec<String>,
    #[serde(default)]
    pub apt: Option<String>,
    #[serde(default)]
    pub dnf: Option<String>,
    #[serde(default)]
    pub pacman: Option<String>,
    #[serde(default)]
    pub flatpak: Option<String>,
    #[serde(default)]
    pub alt_linux: Vec<Alt>,
    #[serde(default)]
    pub alt_windows: Vec<Alt>,
    #[serde(default)]
    pub note: Option<String>,
}

impl PackageRecord {
    fn native_id(&self, pm: Pm) -> Option<&str> {
        match pm {
            Pm::Winget => self.winget.as_deref(),
            Pm::Apt => self.apt.as_deref(),
            Pm::Dnf => self.dnf.as_deref(),
            Pm::Pacman => self.pacman.as_deref(),
            Pm::Flatpak => self.flatpak.as_deref(),
            Pm::Scoop | Pm::Choco | Pm::Snap => None,
        }
    }

    fn has_linux_package(&self) -> bool {
        [&self.apt, &self.dnf, &self.pacman, &self.flatpak].iter().any(|i| i.is_some())
    }

    /// Classification when this app is moved to Linux, from what the record lists.
    pub fn to_linux(&self) -> Class {
        if self.has_linux_package() {
            Class::ExactMatch
        } else if !self.alt_linux.is_empty() {
            Class::AlternativeAvailable
        } else {
            Class::OsExclusive
        }
    }

    /// Classification when this app is moved to Windows.
    pub fn to_windows(&self) -> Class {
        if self.winget.is_some() {
            Class::ExactMatch
        } else if !self.alt_windows.is_empty() {
            Class::AlternativeAvailable
        } else {
            Class::OsExclusive
        }
    }

    fn matches_winget(&self, id: &str) -> bool {
        self.winget.iter().chain(&self.winget_aliases).any(|w| w.eq_ignore_ascii_case(id))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MapFile {
    version: u32,
    packages: Vec<PackageRecord>,
}

#[derive(Debug, Clone)]
pub struct PackageMap {
    pub records: Vec<PackageRecord>,
}

/// Native Linux package manager of the target distribution (Flatpak is a fallback for all).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinuxPm {
    Apt,
    Dnf,
    Pacman,
}

impl LinuxPm {
    fn pm(self) -> Pm {
        match self {
            LinuxPm::Apt => Pm::Apt,
            LinuxPm::Dnf => Pm::Dnf,
            LinuxPm::Pacman => Pm::Pacman,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Windows,
    Linux { native: LinuxPm, flatpak: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Install {
    pub pm: Pm,
    pub id: String,
}

/// The answer for one app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mapping {
    /// The id that was looked up.
    pub query: String,
    pub name: Option<String>,
    pub category: Option<String>,
    /// Effective classification for this target (a record that lists only a package this target
    /// cannot use is downgraded).
    pub class: Class,
    pub install: Option<Install>,
    pub alternatives: Vec<Alt>,
    pub note: Option<String>,
    /// False when the id is not in the map at all.
    pub known: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub exact: usize,
    pub alternative: usize,
    pub exclusive: usize,
    pub unknown: usize,
}

pub fn summarize(mappings: &[Mapping]) -> Summary {
    let mut s = Summary::default();
    for m in mappings {
        match (m.known, m.class) {
            (false, _) => s.unknown += 1,
            (true, Class::ExactMatch) => s.exact += 1,
            (true, Class::AlternativeAvailable) => s.alternative += 1,
            (true, Class::OsExclusive) => s.exclusive += 1,
        }
    }
    s
}

// ---- Validation ---------------------------------------------------------------

pub(crate) fn id_ok(pm: Pm, id: &str) -> bool {
    let chars = |ok: fn(char) -> bool| !id.is_empty() && id.len() <= 128 && id.chars().all(ok);
    match pm {
        Pm::Winget => chars(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '_' | '-')) && !id.starts_with('-'),
        Pm::Apt | Pm::Dnf | Pm::Pacman => {
            chars(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '_' | '-' | '@')) && !id.starts_with(['-', '.'])
        }
        Pm::Flatpak => chars(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) && id.contains('.') && !id.starts_with('-'),
        Pm::Scoop => crate::pkgsource::is_valid_scoop_id(id),
        Pm::Choco => crate::pkgsource::is_valid_choco_id(id),
        Pm::Snap => chars(|c| c.is_ascii_alphanumeric() || matches!(c, '-')) && !id.starts_with('-'),
    }
}

fn alt_pm(kind: AltKind) -> Option<Pm> {
    match kind {
        AltKind::Apt => Some(Pm::Apt),
        AltKind::Dnf => Some(Pm::Dnf),
        AltKind::Pacman => Some(Pm::Pacman),
        AltKind::Flatpak => Some(Pm::Flatpak),
        AltKind::Winget => Some(Pm::Winget),
        AltKind::Web | AltKind::Wine => None,
    }
}

fn validate(records: &[PackageRecord]) -> Vec<String> {
    let mut problems = Vec::new();
    let (mut names, mut winget_ids) = (std::collections::HashSet::new(), std::collections::HashSet::new());
    for r in records {
        let who = if r.name.trim().is_empty() { "<unnamed>" } else { r.name.as_str() };
        if r.name.trim().is_empty() {
            problems.push("a package has no name".into());
        } else if !names.insert(r.name.to_lowercase()) {
            problems.push(format!("{who}: duplicate name"));
        }
        for pm in [Pm::Winget, Pm::Apt, Pm::Dnf, Pm::Pacman, Pm::Flatpak] {
            if let Some(id) = r.native_id(pm) {
                if !id_ok(pm, id) {
                    problems.push(format!("{who}: invalid {pm:?} id {id:?}"));
                }
            }
        }
        for id in r.winget.iter().chain(&r.winget_aliases) {
            if !id_ok(Pm::Winget, id) {
                problems.push(format!("{who}: invalid winget id {id:?}"));
            } else if !winget_ids.insert(id.to_lowercase()) {
                problems.push(format!("{who}: winget id {id} is used by another package"));
            }
        }
        for alt in r.alt_linux.iter().chain(&r.alt_windows) {
            if alt.target.trim().is_empty() {
                problems.push(format!("{who}: an alternative has no target"));
            } else if let Some(pm) = alt_pm(alt.kind).filter(|_| alt.kind.is_package()) {
                if !id_ok(pm, &alt.target) {
                    problems.push(format!("{who}: invalid alternative {:?} id {:?}", alt.kind, alt.target));
                }
            } else if alt.kind == AltKind::Web && !(alt.target.starts_with("https://") && !alt.target.contains(char::is_whitespace)) {
                problems.push(format!("{who}: web alternatives must be https:// links"));
            }
        }
    }
    problems
}

impl PackageMap {
    pub fn from_json(json: &str) -> Result<PackageMap, String> {
        let file: MapFile = serde_json::from_str(json).map_err(|e| format!("invalid package map: {e}"))?;
        if file.version != 1 {
            return Err(format!("unsupported package map version {}", file.version));
        }
        let problems = validate(&file.packages);
        if problems.is_empty() { Ok(PackageMap { records: file.packages }) } else { Err(problems.join("\n")) }
    }

    /// The map shipped inside the agent.
    pub fn embedded() -> PackageMap {
        PackageMap::from_json(EMBEDDED).expect("the embedded packages_map.json is valid (checked by tests)")
    }

    /// Replaces records that match an override record by name or winget id, and appends the rest.
    pub fn with_override(mut self, json: &str) -> Result<PackageMap, String> {
        let extra = PackageMap::from_json(json)?;
        for new in extra.records {
            let same = |old: &PackageRecord| {
                old.name.eq_ignore_ascii_case(&new.name)
                    || new.winget.iter().chain(&new.winget_aliases).any(|w| old.matches_winget(w))
            };
            self.records.retain(|old| !same(old));
            self.records.push(new);
        }
        let problems = validate(&self.records);
        if problems.is_empty() { Ok(self) } else { Err(problems.join("\n")) }
    }

    /// The embedded map plus `<bundle>\packages_map.json` if it exists. A broken override is
    /// ignored and reported in the returned warnings.
    pub fn load(bundle_dir: &Path) -> (PackageMap, Vec<String>) {
        let base = PackageMap::embedded();
        let path = bundle_dir.join(OVERRIDE_FILE);
        if !path.is_file() {
            return (base, Vec::new());
        }
        let merged = fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))
            .and_then(|json| base.clone().with_override(&json));
        match merged {
            Ok(map) => (map, Vec::new()),
            Err(e) => (base, vec![format!("{} was ignored: {e}", path.display())]),
        }
    }

    /// The record that lists `id` for package manager `pm` (case-insensitive).
    pub fn find(&self, pm: Pm, id: &str) -> Option<&PackageRecord> {
        self.records.iter().find(|r| match pm {
            Pm::Winget => r.matches_winget(id),
            _ => r.native_id(pm).is_some_and(|x| x.eq_ignore_ascii_case(id)),
        })
    }

    /// Translates one app. `from` is the package manager `id` belongs to.
    pub fn translate(&self, from: Pm, id: &str, to: Target) -> Mapping {
        let Some(record) = self.find(from, id) else {
            return Mapping {
                query: id.to_string(),
                name: None,
                category: None,
                class: Class::OsExclusive,
                install: None,
                alternatives: Vec::new(),
                note: Some("not in the package map; install it manually on the new system".into()),
                known: false,
            };
        };
        let (install, alternatives) = match to {
            Target::Windows => (
                record.winget.clone().map(|id| Install { pm: Pm::Winget, id }),
                record.alt_windows.clone(),
            ),
            Target::Linux { native, flatpak } => {
                let native_id = record.native_id(native.pm()).map(|id| Install { pm: native.pm(), id: id.to_string() });
                let flat = flatpak.then(|| record.flatpak.clone()).flatten().map(|id| Install { pm: Pm::Flatpak, id });
                (native_id.or(flat), record.alt_linux.clone())
            }
        };
        let class = match (&install, alternatives.is_empty()) {
            (Some(_), _) => Class::ExactMatch,
            (None, false) => Class::AlternativeAvailable,
            (None, true) => Class::OsExclusive,
        };
        let mut note = record.note.clone();
        let listed = match to {
            Target::Windows => record.to_windows(),
            Target::Linux { .. } => record.to_linux(),
        };
        if listed == Class::ExactMatch && class != Class::ExactMatch {
            let extra = "the package exists, but not for this distribution's package manager";
            note = Some(note.map_or_else(|| extra.to_string(), |n| format!("{n} ({extra})")));
        }
        Mapping { query: id.to_string(), name: Some(record.name.clone()), category: Some(record.category.clone()), class, install, alternatives, note, known: true }
    }

    pub fn translate_all(&self, from: Pm, ids: &[&str], to: Target) -> Vec<Mapping> {
        ids.iter().map(|id| self.translate(from, id, to)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UBUNTU: Target = Target::Linux { native: LinuxPm::Apt, flatpak: true };
    const FEDORA: Target = Target::Linux { native: LinuxPm::Dnf, flatpak: true };
    const ARCH: Target = Target::Linux { native: LinuxPm::Pacman, flatpak: false };

    fn map() -> PackageMap {
        PackageMap::embedded()
    }

    #[test]
    fn the_embedded_map_is_valid_and_broad() {
        let m = map();
        assert!(m.records.len() >= 75, "{} records", m.records.len());
        let cats: std::collections::BTreeSet<_> = m.records.iter().map(|r| r.category.as_str()).collect();
        for c in ["dev", "browser", "media", "creative", "utility", "communication", "office", "games", "linux-only"] {
            assert!(cats.contains(c), "missing category {c}");
        }
        // The apps named in the requirements are all there.
        for id in ["Microsoft.VisualStudioCode", "BlenderFoundation.Blender", "OBSProject.OBSStudio", "VideoLAN.VLC", "Git.Git", "Discord.Discord", "Aseprite.Aseprite", "Mozilla.Firefox"] {
            assert!(m.find(Pm::Winget, id).is_some(), "{id}");
        }
        // Every class occurs, so the UI has all three cases to show.
        let classes: std::collections::HashSet<_> = m.records.iter().map(|r| r.to_linux()).collect();
        assert_eq!(classes.len(), 3);
    }

    #[test]
    fn windows_to_linux_picks_the_distros_package_manager_then_flatpak() {
        let m = map();
        let vlc = m.translate(Pm::Winget, "videolan.vlc", UBUNTU);
        assert_eq!((vlc.class, vlc.install.unwrap()), (Class::ExactMatch, Install { pm: Pm::Apt, id: "vlc".into() }));
        let obs = m.translate(Pm::Winget, "OBSProject.OBSStudio", FEDORA);
        assert_eq!(obs.install.unwrap(), Install { pm: Pm::Dnf, id: "obs-studio".into() });
        // No apt package for Chrome: fall back to the Flatpak.
        let chrome = m.translate(Pm::Winget, "Google.Chrome", UBUNTU);
        assert_eq!((chrome.class, chrome.install.unwrap()), (Class::ExactMatch, Install { pm: Pm::Flatpak, id: "com.google.Chrome".into() }));
        // Arch with Flatpak turned off: code is in pacman.
        assert_eq!(m.translate(Pm::Winget, "Microsoft.VisualStudioCode", ARCH).install.unwrap().id, "code");
        // Python aliases resolve to the same record.
        assert_eq!(m.translate(Pm::Winget, "Python.Python.3.11", UBUNTU).install.unwrap().id, "python3");
    }

    #[test]
    fn apps_without_a_native_build_are_flagged_with_alternatives_not_dropped() {
        let m = map();
        let np = m.translate(Pm::Winget, "Notepad++.Notepad++", UBUNTU);
        assert_eq!(np.class, Class::AlternativeAvailable);
        assert!(np.install.is_none() && np.known);
        assert!(np.alternatives.iter().any(|a| a.kind == AltKind::Wine) && np.alternatives.iter().any(|a| a.kind == AltKind::Flatpak));

        let dv = m.translate(Pm::Winget, "BlackmagicDesign.DaVinciResolve", UBUNTU);
        assert_eq!(dv.class, Class::AlternativeAvailable);
        assert_eq!(dv.alternatives[0].kind, AltKind::Web);

        let pt = m.translate(Pm::Winget, "Microsoft.PowerToys", UBUNTU);
        assert_eq!((pt.class, pt.install.is_none(), pt.alternatives.is_empty()), (Class::OsExclusive, true, true));
        assert!(pt.known && pt.note.unwrap().contains("Windows-only"));
    }

    #[test]
    fn unknown_apps_are_reported_as_unknown_never_silently_dropped() {
        let t = map().translate(Pm::Winget, "Some.Unmapped.Tool", UBUNTU);
        assert!(!t.known && t.class == Class::OsExclusive && t.install.is_none());
        assert!(t.note.unwrap().contains("manually"));
    }

    #[test]
    fn a_package_missing_for_the_target_manager_is_downgraded_with_an_explanation() {
        let m = map();
        // Aseprite exists only in pacman: on Ubuntu it is not installable, and there is no alternative.
        let ase = m.translate(Pm::Winget, "Aseprite.Aseprite", UBUNTU);
        assert_eq!((ase.class, ase.install.is_none()), (Class::OsExclusive, true));
        assert!(ase.note.unwrap().contains("not for this distribution"));
        assert_eq!(m.translate(Pm::Winget, "Aseprite.Aseprite", ARCH).install.unwrap().id, "aseprite");
        // Docker Desktop has alternatives per distribution.
        let d = m.translate(Pm::Winget, "Docker.DockerDesktop", FEDORA);
        assert_eq!(d.class, Class::AlternativeAvailable);
        assert!(d.alternatives.iter().any(|a| a.kind == AltKind::Dnf && a.target == "podman"));
    }

    #[test]
    fn linux_to_windows_works_from_every_linux_id() {
        let m = map();
        for (pm, id) in [(Pm::Apt, "obs-studio"), (Pm::Dnf, "obs-studio"), (Pm::Pacman, "obs-studio"), (Pm::Flatpak, "com.obsproject.Studio")] {
            let t = m.translate(pm, id, Target::Windows);
            assert_eq!((t.class, t.install.unwrap().id), (Class::ExactMatch, "OBSProject.OBSStudio".into()), "{pm:?} {id}");
        }
        assert_eq!(m.translate(Pm::Pacman, "code", Target::Windows).install.unwrap().id, "Microsoft.VisualStudioCode");
        let htop = m.translate(Pm::Apt, "htop", Target::Windows);
        assert_eq!(htop.class, Class::AlternativeAvailable);
        assert_eq!(htop.alternatives[0].target, "Microsoft.Sysinternals.ProcessExplorer");
        let tweaks = m.translate(Pm::Apt, "gnome-tweaks", Target::Windows);
        assert_eq!(tweaks.class, Class::OsExclusive);
        assert_eq!(m.translate(Pm::Apt, "wine", Target::Windows).class, Class::OsExclusive);
    }

    #[test]
    fn the_mapping_is_round_trip_consistent() {
        let m = map();
        for r in m.records.iter().filter(|r| r.winget.is_some()) {
            let w = r.winget.as_deref().unwrap();
            for t in [UBUNTU, FEDORA, ARCH] {
                let there = m.translate(Pm::Winget, w, t);
                if let Some(Install { pm, id }) = there.install {
                    let back = m.translate(pm, &id, Target::Windows);
                    assert_eq!(back.install.unwrap().id, w, "{w} -> {pm:?} {id}");
                }
            }
        }
    }

    #[test]
    fn summary_counts_each_class() {
        let m = map();
        let all = m.translate_all(Pm::Winget, &["Git.Git", "Notepad++.Notepad++", "Microsoft.PowerToys", "X.Y"], UBUNTU);
        assert_eq!(summarize(&all), Summary { exact: 1, alternative: 1, exclusive: 1, unknown: 1 });
    }

    #[test]
    fn override_replaces_by_name_or_winget_id_and_appends_new_records() {
        let json = r#"{"version":1,"packages":[
            {"name":"Git (custom)","winget":"Git.Git","apt":"git-all"},
            {"name":"PowerToys","winget":"Microsoft.PowerToys","alt_linux":[{"kind":"flatpak","target":"org.example.Tweaker"}]},
            {"name":"My Tool","winget":"Me.MyTool","pacman":"my-tool"}]}"#;
        let before = map().records.len();
        let merged = map().with_override(json).unwrap();
        assert_eq!(merged.records.len(), before + 1);
        assert_eq!(merged.translate(Pm::Winget, "Git.Git", UBUNTU).install.unwrap().id, "git-all");
        assert_eq!(merged.translate(Pm::Winget, "Microsoft.PowerToys", UBUNTU).class, Class::AlternativeAvailable);
        assert_eq!(merged.translate(Pm::Winget, "Me.MyTool", ARCH).install.unwrap().id, "my-tool");
        // The untouched part of the map is intact.
        assert_eq!(merged.translate(Pm::Winget, "VideoLAN.VLC", UBUNTU).install.unwrap().id, "vlc");
    }

    #[test]
    fn override_file_in_the_bundle_is_used_and_a_broken_one_is_ignored_with_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let (plain, warnings) = PackageMap::load(dir.path());
        assert!(warnings.is_empty());
        assert_eq!(plain.records.len(), map().records.len());

        fs::write(dir.path().join(OVERRIDE_FILE), r#"{"version":1,"packages":[{"name":"Mine","winget":"Me.Mine","apt":"mine"}]}"#).unwrap();
        let (merged, warnings) = PackageMap::load(dir.path());
        assert!(warnings.is_empty());
        assert!(merged.find(Pm::Apt, "mine").is_some());

        fs::write(dir.path().join(OVERRIDE_FILE), "{ not json").unwrap();
        let (fallback, warnings) = PackageMap::load(dir.path());
        assert_eq!(fallback.records.len(), map().records.len());
        assert!(warnings[0].contains("was ignored"), "{warnings:?}");
    }

    #[test]
    fn ids_that_could_inject_into_a_command_line_are_rejected() {
        for bad in [
            r#"{"name":"A","winget":"--override evil"}"#,
            r#"{"name":"A","apt":"git; rm -rf /"}"#,
            r#"{"name":"A","dnf":"$(id)"}"#,
            r#"{"name":"A","pacman":"-Syu"}"#,
            r#"{"name":"A","flatpak":"nodots"}"#,
            r#"{"name":"A","flatpak":"org.x y"}"#,
            r#"{"name":"A","alt_linux":[{"kind":"apt","target":"x && y"}]}"#,
            r#"{"name":"A","alt_linux":[{"kind":"web","target":"javascript:alert(1)"}]}"#,
            r#"{"name":"A","alt_linux":[{"kind":"flatpak","target":""}]}"#,
        ] {
            let json = format!(r#"{{"version":1,"packages":[{bad}]}}"#);
            assert!(PackageMap::from_json(&json).is_err(), "{bad}");
        }
        assert!(PackageMap::from_json(r#"{"version":2,"packages":[]}"#).is_err());
        assert!(PackageMap::from_json(r#"{"version":1,"packages":[{"name":"A","typo_field":1}]}"#).is_err());
    }

    #[test]
    fn duplicates_inside_one_file_are_rejected() {
        let dup_name = r#"{"version":1,"packages":[{"name":"A","winget":"X.A"},{"name":"a","winget":"X.B"}]}"#;
        let dup_id = r#"{"version":1,"packages":[{"name":"A","winget":"X.A"},{"name":"B","winget_aliases":["x.a"]}]}"#;
        assert!(PackageMap::from_json(dup_name).unwrap_err().contains("duplicate name"));
        assert!(PackageMap::from_json(dup_id).unwrap_err().contains("used by another package"));
    }
}
