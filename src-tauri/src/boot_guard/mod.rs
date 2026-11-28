//! Dual-boot guard: keeps a Windows reinstall from breaking Linux boot (ADL-0011).
//!
//! * **Pre-format snapshot** ([`snapshot`]): records the partitions and the ESP's filesystem UUID,
//!   and copies every non-Windows `\EFI\<dir>` (ubuntu, fedora, systemd, ...) into
//!   `\PRE_RECOVERY\boot_guard\`.
//! * **Post-format recovery** ([`recover`]): compares the new ESP with the snapshot, restores what
//!   is missing or overwritten, re-registers firmware entries, and when the ESP's UUID changed
//!   explains it and produces `fix_fstab_uuid.sh` (and patches an accessible `fstab`).
//!
//! **Hard rules, enforced in code and covered by tests**
//! * `\EFI\Microsoft` is never read for backup and never written on restore (Windows owns it).
//!   `\EFI\Boot` (the shared fallback loader) is not backed up either.
//! * Everything that touches the machine (partition listing, mounting the ESP, firmware entries)
//!   goes through [`BootOps`]. The real implementation is only ever run in the VM by the user;
//!   unit tests use a mock over temp directories.
//! * `fstab` edits touch only the ESP line (`/boot/efi`, or a `vfat` entry) whose UUID equals the
//!   old ESP UUID. Root, `/home` and every other line are never modified.

pub mod diff;
pub mod fstab;
pub mod parse;
pub mod recover;
pub mod snapshot;
pub mod uuid;
#[cfg(windows)]
pub mod windows;

#[cfg(test)]
pub(crate) mod mock;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const BOOT_GUARD_DIR: &str = "boot_guard";
pub const SNAPSHOT_FILE: &str = "snapshot.json";
/// Backed-up `\EFI\*` directories live in `boot_guard\efi\<name>\`.
pub const EFI_BACKUP_DIR: &str = "efi";
pub const RESCUE_SCRIPT: &str = "fix_fstab_uuid.sh";
pub const SNAPSHOT_VERSION: u32 = 1;

/// Never copied into a snapshot (Windows owns them; a reinstall recreates them).
const NOT_BACKED_UP: &[&str] = &["microsoft", "boot"];

/// Name as Windows/FAT sees it: trailing dots and spaces are ignored, case is ignored.
fn canonical_dir_name(name: &str) -> String {
    name.trim_end_matches(['.', ' ']).to_lowercase()
}

/// `\EFI\Microsoft`, however it is spelled. Restore refuses to write there.
pub fn is_microsoft_dir(name: &str) -> bool {
    canonical_dir_name(name) == "microsoft"
}

/// Directories a snapshot does not back up.
pub fn is_excluded_from_backup(name: &str) -> bool {
    NOT_BACKED_UP.contains(&canonical_dir_name(name).as_str())
}

/// One plain path component (no separators, stream or drive syntax, `.`/`..`).
fn valid_component(c: &str) -> bool {
    !c.is_empty() && c != "." && c != ".." && !c.contains(['/', '\\', ':', '\0']) && !c.ends_with(['.', ' '])
}

/// A directory name taken from a snapshot.
pub fn valid_dir_name(name: &str) -> bool {
    valid_component(name)
}

/// A `/`-separated path relative to a backed-up directory.
pub fn valid_rel_path(rel: &str) -> bool {
    !rel.is_empty() && rel.split('/').all(valid_component)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartitionKind {
    Esp,
    Msr,
    Basic,
    Recovery,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionInfo {
    pub disk: u32,
    pub number: u32,
    pub kind: PartitionKind,
    pub size_bytes: u64,
    pub filesystem: Option<String>,
    /// FAT volumes: `XXXX-XXXX` (uppercase). Other filesystems: lowercase GUID.
    pub fs_uuid: Option<String>,
    pub label: Option<String>,
}

/// A UEFI firmware boot entry (what `bcdedit /enum firmware` or `efibootmgr` lists).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootEntry {
    pub id: String,
    pub description: String,
    /// Loader path on the ESP, e.g. `\EFI\ubuntu\shimx64.efi`.
    pub path: Option<String>,
}

impl BootEntry {
    pub fn is_windows(&self) -> bool {
        let path = self.path.as_deref().unwrap_or("").to_lowercase().replace('/', "\\");
        path.contains("\\efi\\microsoft\\") || self.description.to_lowercase().contains("windows boot manager")
    }

    /// Same loader file, ignoring case and slash style.
    pub fn same_loader(&self, other: &BootEntry) -> bool {
        match (&self.path, &other.path) {
            (Some(a), Some(b)) => a.replace('/', "\\").eq_ignore_ascii_case(&b.replace('/', "\\")),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EfiFile {
    /// `/`-separated, relative to the backed-up directory.
    pub rel: String,
    pub size_bytes: u64,
    pub blake3: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EfiDir {
    pub name: String,
    pub files: Vec<EfiFile>,
}

/// Written to `boot_guard\snapshot.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootSnapshot {
    pub version: u32,
    pub created_at: String,
    pub os_family: String,
    /// Filesystem UUID of the ESP, normalized to `XXXX-XXXX`.
    pub esp_uuid: Option<String>,
    pub partitions: Vec<PartitionInfo>,
    pub efi_dirs: Vec<EfiDir>,
    /// Directories found on the ESP but deliberately not backed up.
    pub skipped_dirs: Vec<String>,
    pub boot_entries: Vec<BootEntry>,
    /// Names of the non-Windows bootloader directories that were backed up.
    pub linux_loaders: Vec<String>,
    /// Non-fatal problems met while taking the snapshot.
    pub notes: Vec<String>,
}

/// An ESP made reachable as a normal folder.
#[derive(Debug, Clone)]
pub struct MountedEsp {
    /// Folder that contains `EFI\`.
    pub root: PathBuf,
    /// Volume UUID, normalized `XXXX-XXXX`, when it could be read.
    pub uuid: Option<String>,
}

/// Every interaction with the machine's boot configuration. Implementations: the Windows one in
/// [`windows`] (never run on the dev host), and a mock over temp directories in the tests.
pub trait BootOps {
    fn partitions(&self) -> Result<Vec<PartitionInfo>, String>;
    /// Makes the ESP reachable (assigning a temporary letter on Windows).
    fn mount_esp(&self) -> Result<MountedEsp, String>;
    fn unmount_esp(&self, esp: &MountedEsp) -> Result<(), String>;
    /// Firmware boot entries.
    fn boot_entries(&self) -> Result<Vec<BootEntry>, String>;
    /// Adds a firmware entry for `entry.path` (on the mounted ESP). Must append only: never
    /// delete entries and never change the default boot order.
    fn register_entry(&self, esp: &MountedEsp, entry: &BootEntry) -> Result<(), String>;
}

/// Unmounts the ESP when dropped, including on error paths.
pub(crate) struct EspGuard<'a> {
    ops: &'a dyn BootOps,
    pub esp: MountedEsp,
}

impl<'a> EspGuard<'a> {
    pub fn mount(ops: &'a dyn BootOps) -> Result<Self, String> {
        Ok(EspGuard { esp: ops.mount_esp()?, ops })
    }
}

impl Drop for EspGuard<'_> {
    fn drop(&mut self) {
        let _ = self.ops.unmount_esp(&self.esp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microsoft_is_recognized_however_it_is_spelled() {
        for n in ["Microsoft", "MICROSOFT", "microsoft.", "Microsoft ", "microsoft . "] {
            assert!(is_microsoft_dir(n), "{n:?}");
        }
        for n in ["ubuntu", "Microsoft2", "MicrosoftX", "ms"] {
            assert!(!is_microsoft_dir(n), "{n:?}");
        }
        assert!(is_excluded_from_backup("BOOT") && is_excluded_from_backup("Microsoft") && !is_excluded_from_backup("fedora"));
    }

    #[test]
    fn snapshot_paths_must_be_plain_relative_names() {
        assert!(valid_dir_name("ubuntu") && valid_rel_path("grub/x86_64-efi/core.efi") && valid_rel_path("shimx64.efi"));
        for bad in ["", ".", "..", "a/b", r"a\b", "C:", "x:stream", "trail.", "sp "] {
            assert!(!valid_dir_name(bad), "{bad:?}");
        }
        for bad in ["", "../x", "a//b", "a/../b", r"a\b", "/abs", "a/", "C:/x", "a/b:s"] {
            assert!(!valid_rel_path(bad), "{bad:?}");
        }
    }

    #[test]
    fn windows_entries_are_told_apart_from_linux_ones() {
        let e = |d: &str, p: Option<&str>| BootEntry { id: "{1}".into(), description: d.into(), path: p.map(Into::into) };
        assert!(e("Windows Boot Manager", Some(r"\EFI\Microsoft\Boot\bootmgfw.efi")).is_windows());
        assert!(e("x", Some(r"\efi\microsoft\boot\bootmgfw.efi")).is_windows());
        assert!(!e("ubuntu", Some(r"\EFI\ubuntu\shimx64.efi")).is_windows());
        assert!(e("ubuntu", Some(r"\EFI\ubuntu\shimx64.efi")).same_loader(&e("Ubuntu", Some("/EFI/UBUNTU/shimx64.efi"))));
        assert!(!e("a", None).same_loader(&e("a", None)));
    }
}
