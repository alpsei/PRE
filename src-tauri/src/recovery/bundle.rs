//! Layout, staging, verification and atomic commit of a `\PRE_RECOVERY\` bundle.
//!
//! ```text
//! <drive>\PRE_RECOVERY\
//!     PRE.exe            portable agent
//!     manifest.json      version 2.0, blake3 for every blob part and the agent
//!     blobs\*.bin(.partN)
//! ```
//! A bundle is built in `<drive>\PRE_RECOVERY.partial\`, re-read and checked against its recorded
//! blake3 sums, and only then renamed into place, so a half-written bundle never looks complete.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::manifest::{AgentEntry, BackupManifest, BUNDLE_MANIFEST_FILE, MANIFEST_FILE, MANIFEST_VERSION_BUNDLE, OsTarget};
use crate::recovery::integrity::{self, Expected};

pub const BUNDLE_DIR_NAME: &str = "PRE_RECOVERY";
pub const BLOBS_DIR: &str = "blobs";
/// Portable agent name inside the bundle.
pub const AGENT_EXE_NAME: &str = "PRE.exe";
const STAGING_SUFFIX: &str = ".partial";
const REPLACED_SUFFIX: &str = ".old";

pub fn final_dir(target_root: &Path) -> PathBuf {
    target_root.join(BUNDLE_DIR_NAME)
}

pub fn staging_dir(target_root: &Path) -> PathBuf {
    target_root.join(format!("{BUNDLE_DIR_NAME}{STAGING_SUFFIX}"))
}

/// The manifest file of a backup folder: `manifest.json` (bundle) or `backup_manifest.json` (legacy).
pub fn manifest_path(dir: &Path) -> Option<PathBuf> {
    [BUNDLE_MANIFEST_FILE, MANIFEST_FILE].iter().map(|n| dir.join(n)).find(|p| p.is_file())
}

pub fn is_manifest_name(name: &std::ffi::OsStr) -> bool {
    [BUNDLE_MANIFEST_FILE, MANIFEST_FILE].iter().any(|n| name.eq_ignore_ascii_case(n))
}

/// Where the blob files of the backup in `dir` live: `dir\blobs` for bundles, `dir` for legacy backups.
pub fn blob_root(dir: &Path) -> PathBuf {
    if dir.join(BUNDLE_MANIFEST_FILE).is_file() { dir.join(BLOBS_DIR) } else { dir.to_path_buf() }
}

/// Copies `exe` into `bundle` as [`AGENT_EXE_NAME`] (temp file, flush, rename) and records its blake3.
pub fn install_agent(exe: &Path, bundle: &Path) -> io::Result<AgentEntry> {
    let tmp = bundle.join(format!("{AGENT_EXE_NAME}.tmp"));
    let (blake3, size_bytes) = integrity::copy_hashed(exe, &tmp).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })?;
    fs::rename(&tmp, bundle.join(AGENT_EXE_NAME))?;
    Ok(AgentEntry { file: AGENT_EXE_NAME.into(), size_bytes, blake3 })
}

/// Every file of the bundle that the manifest has a checksum for, plus the problems found while
/// listing them (a 2.0 manifest must carry a checksum for each blob file).
pub fn expected_files(dir: &Path, manifest: &BackupManifest) -> (Vec<Expected>, Vec<String>) {
    let strict = manifest.manifest_version == MANIFEST_VERSION_BUNDLE;
    let root = blob_root(dir);
    let (mut files, mut problems) = (Vec::new(), Vec::new());

    let blobs = manifest
        .apps
        .iter()
        .filter_map(|a| a.blob_file.as_deref().map(|b| (b, &a.stats)))
        .chain(manifest.custom_paths.iter().map(|c| (c.blob_file.as_str(), &c.stats)));
    for (blob, stats) in blobs {
        if stats.blob_parts.is_empty() {
            match &stats.blake3 {
                Some(hash) => {
                    files.push(Expected { path: root.join(blob), size_bytes: stats.compressed_size_bytes, blake3: hash.clone() })
                }
                None if strict => problems.push(format!("{blob}: the manifest records no checksum")),
                None => {}
            }
        }
        for part in &stats.blob_parts {
            match &part.blake3 {
                Some(hash) => files.push(Expected { path: root.join(&part.file), size_bytes: part.size_bytes, blake3: hash.clone() }),
                None if strict => problems.push(format!("{}: the manifest records no checksum", part.file)),
                None => {}
            }
        }
    }
    if let Some(agent) = &manifest.agent {
        files.push(Expected { path: dir.join(&agent.file), size_bytes: agent.size_bytes, blake3: agent.blake3.clone() });
    }
    (files, problems)
}

/// Re-reads every checksummed file (in parallel) and compares size and blake3 with the manifest.
/// `Err` lists each problem; a cancelled run reports the cancellation.
pub fn verify_bundle(dir: &Path, manifest: &BackupManifest, cancel: &AtomicBool) -> Result<(), String> {
    verify_bundle_with_progress(dir, manifest, cancel, &|_, _| {})
}

/// [`verify_bundle`] that reports each checked file (see [`integrity::verify_files_with_progress`]).
pub fn verify_bundle_with_progress(
    dir: &Path,
    manifest: &BackupManifest,
    cancel: &AtomicBool,
    on_checked: &(dyn Fn(&Expected, bool) + Sync),
) -> Result<(), String> {
    let (files, mut problems) = expected_files(dir, manifest);
    match integrity::verify_files_with_progress(&files, cancel, on_checked) {
        Ok(found) => problems.extend(found),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(crate::compressor::CANCELLED.into()),
        Err(e) => problems.push(e.to_string()),
    }
    if problems.is_empty() { Ok(()) } else { Err(problems.join("\n")) }
}

/// Moves a finished `staging` folder to `final_dir`. An existing bundle is renamed aside first and
/// removed only after the new one is in place; if the swap fails, the old bundle is put back.
pub fn commit(staging: &Path, final_dir: &Path) -> io::Result<()> {
    let mut aside = final_dir.as_os_str().to_owned();
    aside.push(REPLACED_SUFFIX);
    let aside = PathBuf::from(aside);

    let had_old = final_dir.exists();
    if had_old {
        if aside.exists() {
            fs::remove_dir_all(&aside)?;
        }
        fs::rename(final_dir, &aside).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("cannot replace {} (is PRE running from it?): {e}", final_dir.display()),
            )
        })?;
    }
    if let Err(e) = fs::rename(staging, final_dir) {
        if had_old {
            let _ = fs::rename(&aside, final_dir);
        }
        return Err(e);
    }
    if had_old {
        let _ = fs::remove_dir_all(&aside);
    }
    Ok(())
}

/// What this machine is. Only reads (the Windows product name from the registry); never writes.
pub fn detect_os_target() -> OsTarget {
    OsTarget {
        family: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        version: windows_version(),
    }
}

#[cfg(windows)]
fn windows_version() -> Option<String> {
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;
    let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion").ok()?;
    let name: String = key.get_value("ProductName").ok()?;
    let build: String = key.get_value("CurrentBuildNumber").unwrap_or_default();
    Some(format!("{name} (build {build})").replace(" (build )", ""))
}

#[cfg(not(windows))]
fn windows_version() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{BlobPart, BlobSummary, ManifestCustomPath};

    fn never() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn hex(data: &[u8]) -> String {
        blake3::hash(data).to_hex().to_string()
    }

    /// A 2.0 bundle with one single-file blob, one split blob and the agent.
    fn fixture(dir: &Path) -> BackupManifest {
        fs::create_dir_all(dir.join(BLOBS_DIR)).unwrap();
        fs::write(dir.join(BLOBS_DIR).join("data_a.bin"), b"alpha").unwrap();
        fs::write(dir.join(BLOBS_DIR).join("data_b.bin.part1"), b"be").unwrap();
        fs::write(dir.join(BLOBS_DIR).join("data_b.bin.part2"), b"ta!").unwrap();
        fs::write(dir.join(BUNDLE_MANIFEST_FILE), b"{}").unwrap();
        fs::write(dir.join(AGENT_EXE_NAME), b"MZ-agent").unwrap();
        BackupManifest {
            manifest_version: MANIFEST_VERSION_BUNDLE.into(),
            custom_paths: vec![
                ManifestCustomPath {
                    original_path: r"C:\a".into(),
                    blob_file: "data_a.bin".into(),
                    stats: BlobSummary { compressed_size_bytes: 5, blake3: Some(hex(b"alpha")), ..Default::default() },
                },
                ManifestCustomPath {
                    original_path: r"C:\b".into(),
                    blob_file: "data_b.bin".into(),
                    stats: BlobSummary {
                        compressed_size_bytes: 5,
                        blob_parts: vec![
                            BlobPart { file: "data_b.bin.part1".into(), size_bytes: 2, blake3: Some(hex(b"be")) },
                            BlobPart { file: "data_b.bin.part2".into(), size_bytes: 3, blake3: Some(hex(b"ta!")) },
                        ],
                        ..Default::default()
                    },
                },
            ],
            agent: Some(AgentEntry { file: AGENT_EXE_NAME.into(), size_bytes: 8, blake3: hex(b"MZ-agent") }),
            ..Default::default()
        }
    }

    #[test]
    fn intact_bundle_verifies_and_every_part_is_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let m = fixture(tmp.path());
        let (files, problems) = expected_files(tmp.path(), &m);
        assert!(problems.is_empty());
        assert_eq!(files.len(), 4); // a.bin, two parts, agent
        verify_bundle(tmp.path(), &m, &never()).unwrap();
    }

    #[test]
    fn a_flipped_byte_in_one_chunk_is_reported_by_file_name() {
        let tmp = tempfile::tempdir().unwrap();
        let m = fixture(tmp.path());
        fs::write(tmp.path().join(BLOBS_DIR).join("data_b.bin.part2"), b"ta?").unwrap();
        let err = verify_bundle(tmp.path(), &m, &never()).unwrap_err();
        assert!(err.contains("data_b.bin.part2") && err.contains("blake3 mismatch"), "{err}");
        assert!(!err.contains("part1"));
    }

    #[test]
    fn missing_chunk_and_tampered_agent_are_both_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let m = fixture(tmp.path());
        fs::remove_file(tmp.path().join(BLOBS_DIR).join("data_b.bin.part1")).unwrap();
        fs::write(tmp.path().join(AGENT_EXE_NAME), b"MZ-evil!").unwrap(); // same size
        let err = verify_bundle(tmp.path(), &m, &never()).unwrap_err();
        assert!(err.contains("data_b.bin.part1: cannot be read"), "{err}");
        assert!(err.contains("PRE.exe: blake3 mismatch"), "{err}");
    }

    #[test]
    fn a_2_0_manifest_must_carry_a_checksum_for_each_blob_file() {
        let tmp = tempfile::tempdir().unwrap();
        let mut m = fixture(tmp.path());
        m.custom_paths[0].stats.blake3 = None;
        m.custom_paths[1].stats.blob_parts[1].blake3 = None;
        let err = verify_bundle(tmp.path(), &m, &never()).unwrap_err();
        assert!(err.contains("data_a.bin: the manifest records no checksum"), "{err}");
        assert!(err.contains("data_b.bin.part2: the manifest records no checksum"), "{err}");

        // Legacy manifests simply have nothing to check.
        m.manifest_version = "1.1".into();
        m.agent = None;
        verify_bundle(tmp.path(), &m, &never()).unwrap();
    }

    #[test]
    fn blob_root_follows_the_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join("legacy");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join(MANIFEST_FILE), b"{}").unwrap();
        assert_eq!(blob_root(&legacy), legacy);
        assert_eq!(manifest_path(&legacy), Some(legacy.join(MANIFEST_FILE)));

        let bundle = tmp.path().join("b");
        fixture(&bundle);
        assert_eq!(blob_root(&bundle), bundle.join(BLOBS_DIR));
        assert_eq!(manifest_path(&bundle), Some(bundle.join(BUNDLE_MANIFEST_FILE)));
    }

    #[test]
    fn install_agent_copies_hashes_and_leaves_no_temp_file() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("whatever.exe");
        fs::write(&exe, b"binary bytes").unwrap();
        let out = tmp.path().join("bundle");
        fs::create_dir(&out).unwrap();

        let entry = install_agent(&exe, &out).unwrap();
        assert_eq!(entry.file, "PRE.exe");
        assert_eq!(entry.size_bytes, 12);
        assert_eq!(entry.blake3, hex(b"binary bytes"));
        assert_eq!(fs::read(out.join("PRE.exe")).unwrap(), b"binary bytes");
        assert!(!out.join("PRE.exe.tmp").exists());
    }

    #[test]
    fn commit_publishes_a_new_bundle() {
        let tmp = tempfile::tempdir().unwrap();
        let (staging, fin) = (staging_dir(tmp.path()), final_dir(tmp.path()));
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("x"), b"new").unwrap();

        commit(&staging, &fin).unwrap();
        assert_eq!(fs::read(fin.join("x")).unwrap(), b"new");
        assert!(!staging.exists());
    }

    #[test]
    fn commit_replaces_an_existing_bundle_and_cleans_up() {
        let tmp = tempfile::tempdir().unwrap();
        let (staging, fin) = (staging_dir(tmp.path()), final_dir(tmp.path()));
        fs::create_dir(&fin).unwrap();
        fs::write(fin.join("old"), b"old").unwrap();
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("new"), b"new").unwrap();

        commit(&staging, &fin).unwrap();
        assert!(fin.join("new").is_file() && !fin.join("old").exists());
        let leftovers: Vec<_> = fs::read_dir(tmp.path()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(leftovers, [std::ffi::OsString::from(BUNDLE_DIR_NAME)]);
    }

    #[test]
    fn failed_commit_puts_the_old_bundle_back() {
        let tmp = tempfile::tempdir().unwrap();
        let (staging, fin) = (staging_dir(tmp.path()), final_dir(tmp.path()));
        fs::create_dir(&fin).unwrap();
        fs::write(fin.join("old"), b"old").unwrap();
        // `staging` does not exist, so the second rename fails after the old bundle moved aside.

        assert!(commit(&staging, &fin).is_err());
        assert_eq!(fs::read(fin.join("old")).unwrap(), b"old");
    }
}
