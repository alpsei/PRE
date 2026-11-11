//! Storage discovery: user shell folders, drives and free space.
//!
//! Drive APIs are declared directly against `kernel32` to stay within the approved crates.

use crate::models::{DriveInfo, UserFolder};

/// (key, label, value name under `User Shell Folders`).
#[cfg(windows)]
const SHELL_FOLDERS: &[(&str, &str, &str)] = &[
    ("desktop", "Desktop", "Desktop"),
    ("documents", "Documents", "Personal"),
    ("downloads", "Downloads", "{374DE290-123F-4565-9164-39C4925E467B}"),
    ("pictures", "Pictures", "My Pictures"),
    ("videos", "Videos", "My Video"),
    ("music", "Music", "My Music"),
];

/// Resolves the user's known folders, honoring redirection (e.g. Documents moved to OneDrive).
#[cfg(windows)]
pub fn user_folders() -> Vec<UserFolder> {
    use std::path::Path;
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders")
        .ok();
    let profile = std::env::var("USERPROFILE").unwrap_or_default();

    SHELL_FOLDERS
        .iter()
        .map(|&(key_name, label, value)| {
            let path = key
                .as_ref()
                .and_then(|k| k.get_value::<String, _>(value).ok())
                .map(|raw| expand_env(&raw))
                .unwrap_or_else(|| format!("{profile}\\{label}"));
            UserFolder {
                key: key_name.to_string(),
                label: label.to_string(),
                exists: Path::new(&path).is_dir(),
                path,
            }
        })
        .collect()
}

#[cfg(not(windows))]
pub fn user_folders() -> Vec<UserFolder> {
    Vec::new()
}

/// Fixed, removable and network drives that are currently mounted.
#[cfg(windows)]
pub fn list_drives() -> Vec<DriveInfo> {
    use crate::models::DriveKind;

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;

    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let mask = unsafe { win::GetLogicalDrives() };

    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let root = format!("{}:\\", (b'A' + i) as char);
            let wide_root = win::wide(&root);
            let kind = match unsafe { win::GetDriveTypeW(wide_root.as_ptr()) } {
                DRIVE_FIXED => DriveKind::Fixed,
                DRIVE_REMOVABLE => DriveKind::Removable,
                DRIVE_REMOTE => DriveKind::Network,
                _ => return None, // optical, RAM disks, unknown
            };
            // Fails for empty card readers etc.
            let (free_bytes, total_bytes) = win::free_space(&wide_root)?;
            Some(DriveInfo {
                is_system: root[..2].eq_ignore_ascii_case(&system_drive),
                label: win::volume_label(&wide_root),
                root,
                kind,
                total_bytes,
                free_bytes,
            })
        })
        .collect()
}

#[cfg(not(windows))]
pub fn list_drives() -> Vec<DriveInfo> {
    Vec::new()
}

/// Expands `%VAR%` references (registry `REG_EXPAND_SZ` values come back unexpanded).
/// Unknown variables are left as-is.
#[cfg_attr(not(windows), allow(dead_code))]
fn expand_env(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        match std::env::var(name) {
            Ok(value) if !name.is_empty() => out.push_str(&value),
            _ => {
                out.push('%');
                out.push_str(name);
                out.push('%');
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(windows)]
mod win {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetLogicalDrives() -> u32;
        pub fn GetDriveTypeW(root: *const u16) -> u32;
        fn GetDiskFreeSpaceExW(dir: *const u16, free_to_caller: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
        fn GetVolumeInformationW(
            root: *const u16,
            name: *mut u16,
            name_len: u32,
            serial: *mut u32,
            max_component_len: *mut u32,
            flags: *mut u32,
            fs_name: *mut u16,
            fs_name_len: u32,
        ) -> i32;
    }

    /// NUL-terminated UTF-16.
    pub fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// (free bytes available to this user, total bytes).
    pub fn free_space(wide_root: &[u16]) -> Option<(u64, u64)> {
        let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
        let ok = unsafe { GetDiskFreeSpaceExW(wide_root.as_ptr(), &mut free, &mut total, &mut total_free) };
        (ok != 0).then_some((free, total))
    }

    pub fn volume_label(wide_root: &[u16]) -> String {
        let mut name = [0u16; 261];
        let ok = unsafe {
            GetVolumeInformationW(
                wide_root.as_ptr(),
                name.as_mut_ptr(),
                name.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        };
        if ok == 0 {
            return String::new();
        }
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        String::from_utf16_lossy(&name[..len])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_env_replaces_known_vars_only() {
        let profile = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap();
        let var = if std::env::var("USERPROFILE").is_ok() { "USERPROFILE" } else { "HOME" };
        assert_eq!(expand_env(&format!("%{var}%\\Desktop")), format!("{profile}\\Desktop"));
        assert_eq!(expand_env("%PFA_SURELY_UNSET%\\x"), "%PFA_SURELY_UNSET%\\x");
        assert_eq!(expand_env("50% done"), "50% done");
        assert_eq!(expand_env("no vars"), "no vars");
    }
}
