//! Storage discovery: user shell folders, drives and free space.
//!
//! Drive APIs are declared directly against `kernel32` to stay within the approved crates.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::models::{DriveInfo, DriveKind, UserFolder};

/// How long one drive or folder may take to answer before it is reported as unresponsive.
/// Generous on purpose: a healthy USB stick or external HDD can take several seconds to wake up
/// on first access, and must not be shown as "not responding". The wait never blocks the UI
/// (the commands are async), it only delays the list; a truly stuck drive is still abandoned.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the destination may take to accept a small test file.
pub const WRITE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// FAT12/16/32 cannot store a file of 4 GiB or more (FAT16/12: 2 GiB), so backups to these
/// volumes rely on split blobs. `exFAT` and `NTFS` have no such limit.
pub fn is_fat_family(filesystem: Option<&str>) -> bool {
    matches!(filesystem.map(str::to_ascii_uppercase).as_deref(), Some("FAT" | "FAT16" | "FAT32"))
}

/// Proves `dir` accepts new files by creating, flushing and deleting a small one, with a deadline
/// so a stalled drive can't hang the caller. Catches write-protected sticks and read-only media
/// before a long backup starts. The file system type does not matter.
pub fn check_writable(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(".pfa-write-test-{}", std::process::id()));
    let job: Box<dyn FnOnce() -> std::io::Result<()> + Send> = Box::new(move || {
        let mut file = File::create(&probe)?;
        file.write_all(b"pfa")?;
        file.sync_all()?;
        drop(file);
        fs::remove_file(&probe)
    });
    match run_bounded(vec![job], WRITE_PROBE_TIMEOUT).pop().flatten() {
        Some(Ok(())) => Ok(()),
        Some(Err(e)) => Err(format!(
            "Cannot write to {}: {e}. Is the drive write-protected or read-only?",
            dir.display()
        )),
        None => Err(format!(
            "{} did not accept a test file within {} seconds; the drive may be busy or failing",
            dir.display(),
            WRITE_PROBE_TIMEOUT.as_secs()
        )),
    }
}

/// Runs every job on its own thread and waits for all of them until `timeout` has passed.
/// Jobs that are still running (or failed to start or panicked) come back as `None`; a stuck
/// thread is left behind rather than waited for, so one dead drive can never stall the caller.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn run_bounded<T: Send + 'static>(
    jobs: Vec<Box<dyn FnOnce() -> T + Send>>,
    timeout: Duration,
) -> Vec<Option<T>> {
    let (tx, rx) = mpsc::channel();
    let mut results: Vec<Option<T>> = (0..jobs.len()).map(|_| None).collect();
    for (i, job) in jobs.into_iter().enumerate() {
        let tx = tx.clone();
        let _ = thread::Builder::new().name("pfa-probe".into()).spawn(move || {
            let _ = tx.send((i, job()));
        });
    }
    drop(tx);

    let deadline = Instant::now() + timeout;
    while results.iter().any(Option::is_none) {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((i, value)) => results[i] = Some(value),
            // Timed out, or every remaining thread ended without reporting.
            Err(_) => break,
        }
    }
    results
}

/// What one drive letter turned out to be.
#[cfg_attr(not(windows), allow(dead_code))]
enum Probe {
    /// Optical drives, RAM disks and other types that cannot hold a backup.
    Skip,
    Ready { kind: DriveKind, label: String, filesystem: Option<String>, total_bytes: u64, free_bytes: u64 },
    /// Mounted, but the size query failed (no media, unformatted, locked).
    NotReady { kind: DriveKind },
}

type ProbeFn = Arc<dyn Fn(&str) -> Probe + Send + Sync>;

/// Probes all `roots` in parallel (bounded) and builds the drive list, sorted by drive letter.
/// Every mounted drive of a usable type is returned, including ones that failed or timed out.
#[cfg_attr(not(windows), allow(dead_code))]
fn probe_drives(roots: Vec<String>, probe: ProbeFn, timeout: Duration, system_drive: &str) -> Vec<DriveInfo> {
    let jobs: Vec<Box<dyn FnOnce() -> Probe + Send>> = roots
        .iter()
        .cloned()
        .map(|root| {
            let probe = probe.clone();
            Box::new(move || probe(&root)) as Box<dyn FnOnce() -> Probe + Send>
        })
        .collect();

    let mut drives = Vec::new();
    for (root, result) in roots.into_iter().zip(run_bounded(jobs, timeout)) {
        let is_system = root.get(..2).is_some_and(|d| d.eq_ignore_ascii_case(system_drive));
        let info = |kind, label, filesystem, total_bytes, free_bytes, ready, note: Option<&str>| DriveInfo {
            root: root.clone(),
            label,
            kind,
            total_bytes,
            free_bytes,
            filesystem,
            is_system,
            ready,
            note: note.map(str::to_string),
        };
        drives.push(match result {
            Some(Probe::Skip) => continue,
            // Readiness depends only on the drive answering, never on the file system type:
            // FAT32, exFAT and NTFS are all valid destinations.
            Some(Probe::Ready { kind, label, filesystem, total_bytes, free_bytes }) => {
                info(kind, label, filesystem, total_bytes, free_bytes, true, None)
            }
            Some(Probe::NotReady { kind }) => {
                info(kind, String::new(), None, 0, 0, false, Some("Not ready: no media, or the drive cannot be read"))
            }
            None => info(
                DriveKind::Unknown,
                String::new(),
                None,
                0,
                0,
                false,
                Some("Not responding: the drive is busy or disconnecting. Re-plug it and press Refresh"),
            ),
        });
    }
    drives
}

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
    use std::path::PathBuf;
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders")
        .ok();
    let profile = std::env::var("USERPROFILE").unwrap_or_default();

    let paths: Vec<String> = SHELL_FOLDERS
        .iter()
        .map(|&(_, label, value)| {
            key.as_ref()
                .and_then(|k| k.get_value::<String, _>(value).ok())
                .map(|raw| expand_env(&raw))
                .unwrap_or_else(|| format!("{profile}\\{label}"))
        })
        .collect();

    // A redirected folder on an unreachable share or a stalled sync client can block `is_dir`.
    let checks = paths
        .iter()
        .map(|p| {
            let path = PathBuf::from(p);
            Box::new(move || path.is_dir()) as Box<dyn FnOnce() -> bool + Send>
        })
        .collect();
    let exists = run_bounded(checks, PROBE_TIMEOUT);

    SHELL_FOLDERS
        .iter()
        .zip(paths)
        .zip(exists)
        .map(|((&(key_name, label, _), path), exists)| UserFolder {
            key: key_name.to_string(),
            label: label.to_string(),
            exists: exists.unwrap_or(false),
            path,
        })
        .collect()
}

#[cfg(not(windows))]
pub fn user_folders() -> Vec<UserFolder> {
    Vec::new()
}

/// Fixed, removable (USB) and network drives that are currently mounted.
/// Each drive is probed on its own thread with a deadline ([`PROBE_TIMEOUT`]); a drive that fails
/// or does not answer is still listed, with `ready: false`, instead of being dropped or hanging us.
#[cfg(windows)]
pub fn list_drives() -> Vec<DriveInfo> {
    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let mask = unsafe { win::GetLogicalDrives() };
    let roots = (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i) as char))
        .collect();
    probe_drives(roots, Arc::new(probe_drive), PROBE_TIMEOUT, &system_drive)
}

#[cfg(not(windows))]
pub fn list_drives() -> Vec<DriveInfo> {
    crate::linux_storage::list_drives()
}

#[cfg(windows)]
fn probe_drive(root: &str) -> Probe {
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;

    let wide_root = win::wide(root);
    let kind = match unsafe { win::GetDriveTypeW(wide_root.as_ptr()) } {
        DRIVE_FIXED => DriveKind::Fixed,
        DRIVE_REMOVABLE => DriveKind::Removable,
        DRIVE_REMOTE => DriveKind::Network,
        _ => return Probe::Skip, // optical, RAM disks, unknown
    };
    match win::free_space(&wide_root) {
        Some((free_bytes, total_bytes)) => {
            let (label, filesystem) = win::volume_info(&wide_root);
            Probe::Ready { kind, label, filesystem, total_bytes, free_bytes }
        }
        None => Probe::NotReady { kind },
    }
}

/// Stops Windows from showing "There is no disk in the drive" style dialogs for any file access in
/// this process; the call fails instead of waiting for someone to click the dialog.
/// Call once at startup.
pub fn suppress_drive_dialogs() {
    #[cfg(windows)]
    {
        const SEM_FAILCRITICALERRORS: u32 = 0x0001;
        const SEM_NOOPENFILEERRORBOX: u32 = 0x8000;
        unsafe { win::SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX) };
    }
}

/// Expands `%VAR%` references (registry `REG_EXPAND_SZ` values come back unexpanded).
/// Unknown variables are left as-is.
pub(crate) fn expand_env(raw: &str) -> String {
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
        pub fn SetErrorMode(mode: u32) -> u32;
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

    /// (volume label, file system name such as `NTFS` / `FAT32` / `exFAT`).
    pub fn volume_info(wide_root: &[u16]) -> (String, Option<String>) {
        let mut name = [0u16; 261];
        let mut fs_name = [0u16; 261];
        let ok = unsafe {
            GetVolumeInformationW(
                wide_root.as_ptr(),
                name.as_mut_ptr(),
                name.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs_name.as_mut_ptr(),
                fs_name.len() as u32,
            )
        };
        if ok == 0 {
            return (String::new(), None);
        }
        let text = |buf: &[u16]| {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..len])
        };
        (text(&name), Some(text(&fs_name)).filter(|s| !s.is_empty()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(kind: DriveKind) -> Probe {
        Probe::Ready { kind, label: "X".into(), filesystem: Some("NTFS".into()), total_bytes: 100, free_bytes: 40 }
    }

    #[test]
    fn fat32_and_other_filesystems_are_all_ready_destinations() {
        let probe: ProbeFn = Arc::new(|root| {
            let filesystem = match root {
                "D:\\" => Some("NTFS"),
                "E:\\" => Some("FAT32"),
                "F:\\" => Some("exFAT"),
                _ => None, // file system could not be read: still a working drive
            };
            Probe::Ready {
                kind: DriveKind::Removable,
                label: "USB".into(),
                filesystem: filesystem.map(String::from),
                total_bytes: 64 << 30,
                free_bytes: 60 << 30,
            }
        });
        let roots = ["D:\\", "E:\\", "F:\\", "G:\\"].map(String::from).to_vec();
        let drives = probe_drives(roots, probe, Duration::from_secs(5), "C:");

        assert_eq!(drives.len(), 4);
        for d in &drives {
            assert!(d.ready && d.note.is_none() && !d.is_system, "{d:?}");
            assert!(matches!(d.kind, DriveKind::Removable));
        }
        let fs_of = |r: &str| drives.iter().find(|d| d.root == r).unwrap().filesystem.clone();
        assert_eq!(fs_of("E:\\").as_deref(), Some("FAT32"));
        assert_eq!(fs_of("G:\\"), None);
    }

    #[test]
    fn only_the_fat_family_needs_split_files() {
        for fat in ["FAT32", "fat32", "FAT", "FAT16"] {
            assert!(is_fat_family(Some(fat)), "{fat}");
        }
        for other in ["NTFS", "exFAT", "ReFS", "UDF", ""] {
            assert!(!is_fat_family(Some(other)), "{other}");
        }
        assert!(!is_fat_family(None));
    }

    #[test]
    fn a_writable_folder_passes_and_leaves_nothing_behind() {
        let dir = std::env::temp_dir().join(format!("pfa-writable-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        check_writable(&dir).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "the test file must be removed");

        let err = check_writable(&dir.join("does-not-exist")).unwrap_err();
        assert!(err.contains("Cannot write") && err.contains("write-protected"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stuck_drive_cannot_stall_the_list() {
        let probe: ProbeFn = Arc::new(|root| match root {
            "C:\\" => ready(DriveKind::Fixed),
            "E:\\" => {
                thread::sleep(Duration::from_secs(30)); // a USB stick that never answers
                ready(DriveKind::Removable)
            }
            "F:\\" => Probe::NotReady { kind: DriveKind::Removable }, // empty card reader
            "G:\\" => Probe::Skip,                                    // CD drive
            _ => ready(DriveKind::Removable),
        });
        let roots = ["C:\\", "E:\\", "F:\\", "G:\\", "H:\\"].map(String::from).to_vec();

        let started = Instant::now();
        let drives = probe_drives(roots, probe, Duration::from_millis(300), "C:");
        assert!(started.elapsed() < Duration::from_secs(5), "waited for the stuck drive: {:?}", started.elapsed());
        assert!(PROBE_TIMEOUT >= Duration::from_secs(8), "slow-to-wake USB drives need a generous deadline");

        let by_root = |r: &str| drives.iter().find(|d| d.root == r);
        assert!(by_root("G:\\").is_none(), "optical drives are skipped");
        let roots: Vec<_> = drives.iter().map(|d| d.root.as_str()).collect();
        assert_eq!(roots, ["C:\\", "E:\\", "F:\\", "H:\\"], "order is kept, nothing silently dropped");

        let c = by_root("C:\\").unwrap();
        assert!(c.ready && c.is_system && c.free_bytes == 40);
        let usb = by_root("H:\\").unwrap();
        assert!(usb.ready && !usb.is_system && matches!(usb.kind, DriveKind::Removable));

        let stuck = by_root("E:\\").unwrap();
        assert!(!stuck.ready && matches!(stuck.kind, DriveKind::Unknown));
        assert!(stuck.note.as_deref().unwrap().contains("Not responding"));
        let empty = by_root("F:\\").unwrap();
        assert!(!empty.ready && matches!(empty.kind, DriveKind::Removable));
        assert!(empty.note.as_deref().unwrap().contains("Not ready"));
    }

    #[test]
    fn run_bounded_survives_panics_and_keeps_order() {
        let jobs: Vec<Box<dyn FnOnce() -> u32 + Send>> =
            vec![Box::new(|| 1), Box::new(|| panic!("probe blew up")), Box::new(|| 3)];
        let started = Instant::now();
        let out = run_bounded(jobs, Duration::from_secs(10));
        assert!(started.elapsed() < Duration::from_secs(5), "a panicking job must not cost the whole timeout");
        assert_eq!(out, [Some(1), None, Some(3)]);
    }

    #[cfg(windows)]
    #[test]
    fn real_drive_list_is_prompt_and_includes_the_system_drive() {
        let started = Instant::now();
        let drives = list_drives();
        assert!(started.elapsed() < PROBE_TIMEOUT + Duration::from_secs(2));
        assert!(drives.iter().any(|d| d.is_system && d.ready && d.total_bytes > 0), "{drives:?}");
    }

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
