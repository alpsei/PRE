//! Pre-format snapshot: partitions, ESP UUID, firmware entries, and a copy of every non-Windows
//! `\EFI\<dir>`, written under `<bundle>\boot_guard\`.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use walkdir::WalkDir;

use super::uuid::normalize_fat_uuid;
use super::{
    BOOT_GUARD_DIR, BootOps, BootSnapshot, EFI_BACKUP_DIR, EfiDir, EfiFile, EspGuard, SNAPSHOT_FILE, SNAPSHOT_VERSION,
    is_excluded_from_backup, valid_dir_name, valid_rel_path,
};
use crate::compressor::CANCELLED;
use crate::manifest;
use crate::recovery::integrity::{self, Expected};

pub fn boot_guard_dir(bundle_dir: &Path) -> PathBuf {
    bundle_dir.join(BOOT_GUARD_DIR)
}

/// Where the backed-up copy of `\EFI\<name>\<rel>` lives inside the bundle.
pub fn backup_file(bundle_dir: &Path, dir: &str, rel: &str) -> PathBuf {
    let mut path = boot_guard_dir(bundle_dir).join(EFI_BACKUP_DIR).join(dir);
    path.extend(rel.split('/'));
    path
}

/// Reads the ESP through `ops` and writes the snapshot into `bundle_dir\boot_guard\`.
/// Nothing on the machine is changed; the ESP is only read. On failure the partial
/// `boot_guard` folder is removed.
pub fn take_snapshot(ops: &dyn BootOps, bundle_dir: &Path, cancel: &AtomicBool) -> Result<BootSnapshot, String> {
    let root = boot_guard_dir(bundle_dir);
    let result = build(ops, bundle_dir, cancel);
    if result.is_err() {
        let _ = fs::remove_dir_all(&root);
    }
    result
}

fn build(ops: &dyn BootOps, bundle_dir: &Path, cancel: &AtomicBool) -> Result<BootSnapshot, String> {
    let mut notes = Vec::new();
    let partitions = ops.partitions().unwrap_or_else(|e| {
        notes.push(format!("partition table not read: {e}"));
        Vec::new()
    });
    let guard = EspGuard::mount(ops).map_err(|e| format!("cannot reach the EFI System Partition: {e}"))?;
    let esp_uuid = guard.esp.uuid.as_deref().and_then(normalize_fat_uuid);
    if esp_uuid.is_none() {
        notes.push("the ESP's filesystem UUID could not be read; a UUID change cannot be detected after the reinstall".into());
    }

    fs::create_dir_all(boot_guard_dir(bundle_dir).join(EFI_BACKUP_DIR)).map_err(|e| e.to_string())?;
    let (mut efi_dirs, mut skipped_dirs) = (Vec::new(), Vec::new());
    let efi_root = guard.esp.root.join("EFI");
    let mut names: Vec<String> = match fs::read_dir(&efi_root) {
        Ok(rd) => rd
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(e) => {
            notes.push(format!("no readable \\EFI folder on the ESP ({e})"));
            Vec::new()
        }
    };
    names.sort_by_key(|n| n.to_lowercase());
    for name in names {
        if is_excluded_from_backup(&name) {
            skipped_dirs.push(name);
        } else if !valid_dir_name(&name) {
            notes.push(format!("\\EFI\\{name} has an unusual name and was not backed up"));
            skipped_dirs.push(name);
        } else {
            let files = copy_dir(&efi_root.join(&name), bundle_dir, &name, cancel)
                .map_err(|e| format!("cannot back up \\EFI\\{name}: {e}"))?;
            efi_dirs.push(EfiDir { name, files });
        }
    }

    let boot_entries = ops.boot_entries().unwrap_or_else(|e| {
        notes.push(format!("firmware boot entries not read: {e}"));
        Vec::new()
    });
    let snapshot = BootSnapshot {
        version: SNAPSHOT_VERSION,
        created_at: manifest::timestamps(SystemTime::now()).0,
        os_family: std::env::consts::OS.into(),
        esp_uuid,
        partitions,
        linux_loaders: efi_dirs.iter().map(|d| d.name.clone()).collect(),
        efi_dirs,
        skipped_dirs,
        boot_entries,
        notes,
    };
    write_json_atomic(&boot_guard_dir(bundle_dir).join(SNAPSHOT_FILE), &snapshot).map_err(|e| format!("cannot write the snapshot: {e}"))?;
    Ok(snapshot)
}

/// Copies every file below `src` into the bundle (temp file, flush, rename) and records its blake3.
fn copy_dir(src: &Path, bundle_dir: &Path, name: &str, cancel: &AtomicBool) -> io::Result<Vec<EfiFile>> {
    let mut files = Vec::new();
    for entry in WalkDir::new(src).min_depth(1).follow_links(false).sort_by_file_name() {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, CANCELLED));
        }
        let entry = entry.map_err(io::Error::other)?;
        if !entry.file_type().is_file() {
            continue;
        }
        let rel_path = entry.path().strip_prefix(src).map_err(io::Error::other)?;
        let parts: Option<Vec<&str>> = rel_path.components().map(|c| c.as_os_str().to_str()).collect();
        let rel = parts
            .map(|p| p.join("/"))
            .filter(|r| valid_rel_path(r))
            .ok_or_else(|| io::Error::other(format!("unsupported file name {}", rel_path.display())))?;
        let dest = backup_file(bundle_dir, name, &rel);
        fs::create_dir_all(dest.parent().expect("backup files have a parent"))?;
        let tmp = sibling_tmp(&dest);
        let (blake3, size_bytes) = integrity::copy_hashed(entry.path(), &tmp).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })?;
        fs::rename(&tmp, &dest)?;
        files.push(EfiFile { rel, size_bytes, blake3 });
    }
    Ok(files)
}

/// `<path>.pre-tmp`, next to `path` (never replaces its extension).
pub(crate) fn sibling_tmp(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".pre-tmp");
    PathBuf::from(name)
}

pub fn load_snapshot(bundle_dir: &Path) -> Result<BootSnapshot, String> {
    let path = boot_guard_dir(bundle_dir).join(SNAPSHOT_FILE);
    let bytes = fs::read(&path).map_err(|e| format!("no boot guard snapshot in this bundle ({}: {e})", path.display()))?;
    let snapshot: BootSnapshot =
        serde_json::from_slice(&bytes).map_err(|e| format!("{} is not a valid snapshot: {e}", path.display()))?;
    if snapshot.version > SNAPSHOT_VERSION {
        return Err(format!("snapshot version {} is newer than this agent understands ({SNAPSHOT_VERSION})", snapshot.version));
    }
    Ok(snapshot)
}

/// Checks names and re-reads every backed-up file against its blake3. `Err` lists the problems;
/// recovery refuses to touch the ESP while any exist.
pub fn verify_backup(bundle_dir: &Path, snapshot: &BootSnapshot, cancel: &AtomicBool) -> Result<(), String> {
    let (mut expected, mut problems) = (Vec::new(), Vec::new());
    for dir in &snapshot.efi_dirs {
        if !valid_dir_name(&dir.name) {
            problems.push(format!("invalid directory name {:?} in the snapshot", dir.name));
            continue;
        }
        for file in &dir.files {
            if valid_rel_path(&file.rel) {
                expected.push(Expected {
                    path: backup_file(bundle_dir, &dir.name, &file.rel),
                    size_bytes: file.size_bytes,
                    blake3: file.blake3.clone(),
                });
            } else {
                problems.push(format!("invalid file path {:?} in \\EFI\\{}", file.rel, dir.name));
            }
        }
    }
    match integrity::verify_files(&expected, cancel) {
        Ok(found) => problems.extend(found),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(CANCELLED.into()),
        Err(e) => problems.push(e.to_string()),
    }
    if problems.is_empty() { Ok(()) } else { Err(problems.join("\n")) }
}

/// Writes `value` as pretty JSON through a temp file and a rename.
pub(crate) fn write_json_atomic<T: serde::Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    write_bytes_atomic(path, &json)
}

pub(crate) fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let result = (|| {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
