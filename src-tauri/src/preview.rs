//! Read-only previews for the wizard: what a different operating system can take over, what the
//! boot guard would back up, and whether the answer files leave partitioning to the person.
//! Nothing here writes anything; the machine is reached through [`BootOps`] only.

use std::fs;

use serde::{Deserialize, Serialize};

use crate::backup::{UnattendExport, export_from_request};
use crate::boot_guard::uuid::normalize_fat_uuid;
use crate::boot_guard::{BootOps, EspGuard, is_excluded_from_backup, is_microsoft_dir, valid_dir_name};
use crate::migrate::packages::{Alt, Class, LinuxPm, PackageMap, Pm, Target};
use crate::migrate::paths::{self, CrossOs, Os};
use crate::models::UnattendRequest;
use crate::unattend::{autounattend, linux_export, safety};

// ---- What a different OS can take over ---------------------------------------------------------

/// The machine the backup will be restored onto (the wizard's selector).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Windows,
    /// Ubuntu, Debian and derivatives (`apt`).
    Ubuntu,
    Fedora,
    Arch,
}

impl TargetKind {
    fn os(self) -> Os {
        if self == TargetKind::Windows { Os::Windows } else { Os::Linux }
    }

    fn target(self) -> Target {
        let native = match self {
            TargetKind::Windows => return Target::Windows,
            TargetKind::Ubuntu => LinuxPm::Apt,
            TargetKind::Fedora => LinuxPm::Dnf,
            TargetKind::Arch => LinuxPm::Pacman,
        };
        Target::Linux { native, flatpak: true }
    }
}

/// What the scan knows about one app.
#[derive(Debug, Clone, Deserialize)]
pub struct PreviewApp {
    pub name: String,
    pub winget_id: Option<String>,
    /// Profile locations, e.g. `%APPDATA%\Code\User`.
    #[serde(default)]
    pub profile_templates: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Compat {
    ExactMatch,
    AlternativeAvailable,
    OsExclusive,
    /// Not in the package map (or not recognized at all): reinstalled by hand.
    Unrecognized,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfilePreview {
    pub template: String,
    pub migrates: bool,
    /// Where it lands on the target (when it migrates).
    pub target: Option<String>,
    /// Only these sub-paths are taken over (empty = everything that is not OS-specific).
    pub only: Vec<String>,
    /// Why it stays behind (when it does).
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppPreview {
    pub name: String,
    pub winget_id: Option<String>,
    pub compat: Compat,
    /// The package that would be installed, e.g. `apt git`.
    pub install: Option<String>,
    /// Substitutes when there is no package, e.g. `flatpak: org.example.App`.
    pub alternatives: Vec<String>,
    pub note: Option<String>,
    pub profiles: Vec<ProfilePreview>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CompatSummary {
    pub exact_match: usize,
    pub alternative_available: usize,
    pub os_exclusive: usize,
    pub unrecognized: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationPreview {
    pub target: TargetKind,
    pub apps: Vec<AppPreview>,
    pub summary: CompatSummary,
}

fn describe_alt(a: &Alt) -> String {
    format!("{:?}: {}", a.kind, a.target).to_lowercase()
}

pub fn preview_migration(map: &PackageMap, kind: TargetKind, apps: &[PreviewApp]) -> MigrationPreview {
    let to = kind.os();
    let mut summary = CompatSummary::default();
    let apps = apps
        .iter()
        .map(|app| {
            let profiles = app
                .profile_templates
                .iter()
                .map(|template| match paths::translate(Os::Windows, to, template) {
                    CrossOs::Migrate { target, only, .. } => {
                        ProfilePreview { template: template.clone(), migrates: true, target: Some(target), only, reason: None }
                    }
                    CrossOs::SkipCrossOs { reason } => {
                        ProfilePreview { template: template.clone(), migrates: false, target: None, only: Vec::new(), reason: Some(reason) }
                    }
                })
                .collect();
            let (compat, install, alternatives, note) = match (&app.winget_id, kind) {
                (None, _) => (Compat::Unrecognized, None, Vec::new(), Some("not recognized; install it manually".to_string())),
                (Some(_), TargetKind::Windows) => (Compat::ExactMatch, Some("winget".to_string()), Vec::new(), None),
                (Some(id), _) => {
                    let m = map.translate(Pm::Winget, id, kind.target());
                    let compat = match (m.known, m.class) {
                        (false, _) => Compat::Unrecognized,
                        (true, Class::ExactMatch) => Compat::ExactMatch,
                        (true, Class::AlternativeAvailable) => Compat::AlternativeAvailable,
                        (true, Class::OsExclusive) => Compat::OsExclusive,
                    };
                    let install = m.install.map(|i| format!("{} {}", format!("{:?}", i.pm).to_lowercase(), i.id));
                    (compat, install, m.alternatives.iter().map(describe_alt).collect(), m.note)
                }
            };
            match compat {
                Compat::ExactMatch => summary.exact_match += 1,
                Compat::AlternativeAvailable => summary.alternative_available += 1,
                Compat::OsExclusive => summary.os_exclusive += 1,
                Compat::Unrecognized => summary.unrecognized += 1,
            }
            AppPreview { name: app.name.clone(), winget_id: app.winget_id.clone(), compat, install, alternatives, note, profiles }
        })
        .collect();
    MigrationPreview { target: kind, apps, summary }
}

// ---- What the boot guard would back up ----------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct EfiDirPreview {
    pub name: String,
    pub backed_up: bool,
    /// Why a folder is left alone.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BootGuardPreview {
    /// False when the EFI partition could not be read (legacy BIOS, no administrator rights, not Windows).
    pub available: bool,
    pub reason: Option<String>,
    pub esp_uuid: Option<String>,
    pub efi_dirs: Vec<EfiDirPreview>,
    /// Firmware boot entries (descriptions), for context.
    pub firmware_entries: Vec<String>,
    /// `\EFI\Microsoft` is never read for backup and never written on restore.
    pub microsoft_untouched: bool,
}

impl BootGuardPreview {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        BootGuardPreview {
            available: false,
            reason: Some(reason.into()),
            esp_uuid: None,
            efi_dirs: Vec::new(),
            firmware_entries: Vec::new(),
            microsoft_untouched: true,
        }
    }
}

/// Lists `\EFI\*` the way the snapshot would treat it. Mounts the partition read-only in effect:
/// nothing is copied or changed, and it is released again.
pub fn preview_boot_guard(ops: &dyn BootOps) -> BootGuardPreview {
    let guard = match EspGuard::mount(ops) {
        Ok(g) => g,
        Err(e) => return BootGuardPreview::unavailable(format!("the EFI System Partition could not be reached: {e}")),
    };
    let mut names: Vec<String> = fs::read_dir(guard.esp.root.join("EFI"))
        .map(|rd| rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort_by_key(|n| n.to_lowercase());
    let efi_dirs = names
        .into_iter()
        .map(|name| {
            let (backed_up, note) = if is_microsoft_dir(&name) {
                (false, Some("Windows owns this folder; it is never read or written".to_string()))
            } else if is_excluded_from_backup(&name) {
                (false, Some("shared fallback loader; Windows recreates it".to_string()))
            } else if !valid_dir_name(&name) {
                (false, Some("unusual name; left alone".to_string()))
            } else {
                (true, None)
            };
            EfiDirPreview { name, backed_up, note }
        })
        .collect();
    BootGuardPreview {
        available: true,
        reason: None,
        esp_uuid: guard.esp.uuid.as_deref().and_then(normalize_fat_uuid),
        efi_dirs,
        firmware_entries: ops.boot_entries().map(|e| e.into_iter().map(|b| b.description).collect()).unwrap_or_default(),
        microsoft_untouched: true,
    }
}

// ---- Do the answer files leave partitioning to the person? ----------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct AnswerFilePreview {
    pub file: String,
    /// `windows`, `ubuntu` or `fedora`.
    pub family: String,
    pub bytes: usize,
    /// True when the generated text contains no disk directive (checked on the text itself).
    pub interactive_partitioning: bool,
    /// The directives that were found, if any.
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnattendPreview {
    pub files: Vec<AnswerFilePreview>,
    pub all_interactive: bool,
}

/// Generates exactly what a build would write for `request`, and checks each text.
pub fn preview_unattend(request: &UnattendRequest) -> Result<UnattendPreview, String> {
    let Some(UnattendExport { windows, ubuntu, fedora }) = export_from_request(request) else {
        return Ok(UnattendPreview { files: Vec::new(), all_interactive: true });
    };
    let mut files = Vec::new();
    let mut add = |file: &str, family: &str, text: String, problems: Vec<String>| {
        files.push(AnswerFilePreview { file: file.into(), family: family.into(), bytes: text.len(), interactive_partitioning: problems.is_empty(), problems });
    };
    if let Some(w) = windows {
        let xml = autounattend::generate(&w).map_err(|e| e.to_string())?;
        let problems = safety::windows_problems(&xml);
        add(autounattend::FILE_NAME, "windows", xml, problems);
    }
    if let Some(u) = ubuntu {
        let yaml = linux_export::autoinstall_yaml(&u)?;
        let problems = safety::ubuntu_problems(&yaml);
        add(linux_export::AUTOINSTALL_FILE, "ubuntu", yaml, problems);
    }
    if let Some(f) = fedora {
        let ks = linux_export::kickstart(&f)?;
        let problems = safety::fedora_problems(&ks);
        add(linux_export::KICKSTART_FILE, "fedora", ks, problems);
    }
    let all_interactive = files.iter().all(|f| f.interactive_partitioning);
    Ok(UnattendPreview { files, all_interactive })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boot_guard::mock::MockBootOps;

    fn app(name: &str, id: Option<&str>, profiles: &[&str]) -> PreviewApp {
        PreviewApp { name: name.into(), winget_id: id.map(Into::into), profile_templates: profiles.iter().map(|s| s.to_string()).collect() }
    }

    fn sample() -> Vec<PreviewApp> {
        vec![
            app("Git", Some("Git.Git"), &[r"%USERPROFILE%\.gitconfig"]),
            app("Notepad++", Some("Notepad++.Notepad++"), &[]),
            app("PowerToys", Some("Microsoft.PowerToys"), &[]),
            app("VS Code", Some("Microsoft.VisualStudioCode"), &[r"%APPDATA%\Code\User"]),
            app("Chrome", Some("Google.Chrome"), &[r"%LOCALAPPDATA%\Google\Chrome\User Data"]),
            app("Mystery", None, &[]),
        ]
    }

    #[test]
    fn badges_follow_the_package_map_per_target() {
        let map = PackageMap::embedded();
        let ubuntu = preview_migration(&map, TargetKind::Ubuntu, &sample());
        let by = |n: &str| ubuntu.apps.iter().find(|a| a.name == n).unwrap();
        assert_eq!((by("Git").compat, by("Git").install.as_deref()), (Compat::ExactMatch, Some("apt git")));
        assert_eq!(by("VS Code").install.as_deref(), Some("flatpak com.visualstudio.code"));
        assert_eq!(by("Notepad++").compat, Compat::AlternativeAvailable);
        assert!(by("Notepad++").alternatives.iter().any(|a| a.starts_with("flatpak:")), "{:?}", by("Notepad++").alternatives);
        assert_eq!(by("PowerToys").compat, Compat::OsExclusive);
        assert_eq!(by("Mystery").compat, Compat::Unrecognized);
        let s = &ubuntu.summary;
        assert_eq!((s.exact_match, s.alternative_available, s.os_exclusive, s.unrecognized), (3, 1, 1, 1));

        // Fedora and Arch pick their own package manager.
        assert_eq!(preview_migration(&map, TargetKind::Fedora, &sample()).apps[0].install.as_deref(), Some("dnf git"));
        assert_eq!(preview_migration(&map, TargetKind::Arch, &sample()).apps[0].install.as_deref(), Some("pacman git"));
    }

    #[test]
    fn profiles_say_where_they_go_or_why_they_stay() {
        let map = PackageMap::embedded();
        let p = preview_migration(&map, TargetKind::Ubuntu, &sample());
        let code = &p.apps[3].profiles[0];
        assert!(code.migrates && code.target.as_deref() == Some("~/.config/Code/User") && code.only.contains(&"settings.json".to_string()));
        let chrome = &p.apps[4].profiles[0];
        assert!(chrome.migrates && chrome.target.as_deref() == Some("~/.config/google-chrome"), "{chrome:?}");
        assert_eq!(chrome.only, ["Default/Bookmarks"], "only the bookmarks cross over");
        let firefox = [app("Firefox", Some("Mozilla.Firefox"), &[r"%APPDATA%\Mozilla\Firefox"])];
        let ff = &preview_migration(&map, TargetKind::Ubuntu, &firefox).apps[0].profiles[0];
        assert!(!ff.migrates && ff.reason.as_deref().unwrap().contains("no known equivalent"), "{ff:?}");
        assert_eq!(p.apps[0].profiles[0].target.as_deref(), Some("~/.gitconfig"));
    }

    #[test]
    fn windows_to_windows_keeps_everything() {
        let w = preview_migration(&PackageMap::embedded(), TargetKind::Windows, &sample());
        assert_eq!(w.summary.exact_match, 5);
        assert_eq!(w.summary.unrecognized, 1);
        assert!(w.apps[4].profiles[0].migrates, "same OS: the Chrome profile is not thinned");
        assert!(w.apps.iter().filter(|a| a.install.is_some()).all(|a| a.install.as_deref() == Some("winget")));
    }

    fn put(root: &std::path::Path, rel: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"x").unwrap();
    }

    #[test]
    fn the_boot_preview_lists_efi_folders_and_leaves_microsoft_alone() {
        let esp = tempfile::tempdir().unwrap();
        for f in ["EFI/Microsoft/Boot/bootmgfw.efi", "EFI/Boot/bootx64.efi", "EFI/ubuntu/shimx64.efi", "EFI/fedora/shim.efi"] {
            put(esp.path(), f);
        }
        let ops = MockBootOps::new(esp.path(), Some("abcd1234"));
        let preview = preview_boot_guard(&ops);
        assert!(preview.available && preview.microsoft_untouched);
        assert_eq!(preview.esp_uuid.as_deref(), Some("ABCD-1234"));
        let by = |n: &str| preview.efi_dirs.iter().find(|d| d.name == n).unwrap();
        assert!(by("ubuntu").backed_up && by("fedora").backed_up);
        assert!(!by("Microsoft").backed_up && by("Microsoft").note.as_deref().unwrap().contains("never read or written"));
        assert!(!by("Boot").backed_up);
        assert_eq!((ops.mounts.get(), ops.unmounts.get()), (1, 1), "released again");
        assert_eq!(fs::read(esp.path().join("EFI/ubuntu/shimx64.efi")).unwrap(), b"x");
    }

    #[test]
    fn an_unreachable_esp_is_reported_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let mut ops = MockBootOps::new(tmp.path(), None);
        ops.fail_mount = true;
        let preview = preview_boot_guard(&ops);
        assert!(!preview.available && preview.reason.as_deref().unwrap().contains("EFI System Partition"));
        assert!(preview.efi_dirs.is_empty() && preview.microsoft_untouched);
        assert!(!BootGuardPreview::unavailable("not Windows").available);
    }

    #[test]
    fn the_answer_file_check_reads_the_generated_text() {
        let all = preview_unattend(&UnattendRequest { windows: true, ubuntu: true, fedora: true, ..Default::default() }).unwrap();
        assert_eq!(all.files.iter().map(|f| f.file.as_str()).collect::<Vec<_>>(), ["autounattend.xml", "autoinstall.yaml", "ks.cfg"]);
        assert!(all.all_interactive && all.files.iter().all(|f| f.interactive_partitioning && f.bytes > 200 && f.problems.is_empty()));

        let one = preview_unattend(&UnattendRequest { ubuntu: true, ..Default::default() }).unwrap();
        assert_eq!(one.files.len(), 1);
        assert!(preview_unattend(&UnattendRequest::default()).unwrap().files.is_empty());
        assert!(preview_unattend(&UnattendRequest { windows: true, language: Some("x\"y".into()), ..Default::default() }).is_err());
    }
}
