//! Post-format recovery: put back Linux bootloader files and entries that a Windows reinstall
//! removed, and deal with a changed ESP UUID.
//!
//! Order of work, all behind [`BootOps`]:
//! 1. verify the backed-up files (blake3) and every name in the snapshot: any problem aborts
//!    before the ESP is touched;
//! 2. mount the ESP and compare it with the snapshot;
//! 3. restore missing or overwritten files, never writing `\EFI\Microsoft`;
//! 4. re-register firmware entries that vanished (append only);
//! 5. if the ESP's UUID changed: warn, write `boot_guard\fix_fstab_uuid.sh`, and patch an
//!    `fstab` the caller points at (ESP line only).
//!
//! With `dry_run` nothing is written anywhere and the report says what would happen.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::Serialize;

use super::diff::{self, UuidChange};
use super::fstab::{self, FstabOutcome};
use super::snapshot::{backup_file, boot_guard_dir, load_snapshot, sibling_tmp, verify_backup, write_bytes_atomic};
use super::{BootEntry, BootOps, BootSnapshot, EspGuard, RESCUE_SCRIPT, is_microsoft_dir, valid_dir_name, valid_rel_path};
use crate::compressor::CANCELLED;
use crate::recovery::integrity;

#[derive(Debug, Clone, Default)]
pub struct RecoverOptions {
    pub dry_run: bool,
    /// An `fstab` reachable from this machine (a Linux runtime, or a mounted/linked root). Patched
    /// in place, ESP line only, after a `.pre-pre.bak` copy.
    pub fstab_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DirStatus {
    Intact,
    Restored,
    WouldRestore,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirAction {
    pub name: String,
    pub status: DirStatus,
    pub files: usize,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    Present,
    Registered,
    WouldRegister,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct EntryAction {
    pub description: String,
    pub path: Option<String>,
    pub status: EntryStatus,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FstabReport {
    pub path: String,
    pub outcome: String,
    pub changed_lines: usize,
    pub written: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UuidReport {
    pub old: Option<String>,
    pub new: Option<String>,
    pub changed: bool,
    /// `boot_guard\fix_fstab_uuid.sh` (reported in a dry run too, but only written when it is not one).
    pub rescue_script: Option<String>,
    pub script_written: bool,
    pub fstab: Option<FstabReport>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecoveryReport {
    pub dry_run: bool,
    pub dirs: Vec<DirAction>,
    /// Snapshot directories that were refused because they are (or look like) `\EFI\Microsoft`.
    pub protected_skipped: Vec<String>,
    pub entries: Vec<EntryAction>,
    pub uuid: UuidReport,
    pub warnings: Vec<String>,
}

pub fn recover(
    ops: &dyn BootOps,
    bundle_dir: &Path,
    opts: &RecoverOptions,
    cancel: &AtomicBool,
) -> Result<RecoveryReport, String> {
    let snapshot = load_snapshot(bundle_dir)?;
    verify_backup(bundle_dir, &snapshot, cancel)
        .map_err(|problems| format!("The boot guard backup failed verification; the ESP was not touched:\n{problems}"))?;

    let guard = EspGuard::mount(ops).map_err(|e| format!("cannot reach the EFI System Partition: {e}"))?;
    let esp = &guard.esp;
    let mut warnings = Vec::new();

    let protected_skipped: Vec<String> =
        snapshot.efi_dirs.iter().filter(|d| is_microsoft_dir(&d.name)).map(|d| d.name.clone()).collect();
    if !protected_skipped.is_empty() {
        warnings.push("the snapshot lists \\EFI\\Microsoft; it was ignored because Windows owns that folder".into());
    }

    let diffs = diff::diff_efi(&snapshot, &esp.root, cancel).map_err(|e| match e.kind() {
        io::ErrorKind::Interrupted => CANCELLED.to_string(),
        _ => format!("cannot read the ESP: {e}"),
    })?;

    let mut dirs = Vec::new();
    for d in &diffs {
        let todo: Vec<&str> = d.missing.iter().chain(&d.different).map(String::as_str).collect();
        if todo.is_empty() {
            dirs.push(DirAction { name: d.name.clone(), status: DirStatus::Intact, files: 0, detail: None });
        } else if opts.dry_run {
            dirs.push(DirAction {
                name: d.name.clone(),
                status: DirStatus::WouldRestore,
                files: todo.len(),
                detail: Some(format!("{} missing, {} overwritten", d.missing.len(), d.different.len())),
            });
        } else {
            match restore_files(bundle_dir, &esp.root, &snapshot, &d.name, &todo, cancel) {
                Ok(n) => dirs.push(DirAction { name: d.name.clone(), status: DirStatus::Restored, files: n, detail: None }),
                Err(e) if e == CANCELLED => return Err(e),
                Err(e) => {
                    warnings.push(format!("\\EFI\\{}: {e}", d.name));
                    dirs.push(DirAction { name: d.name.clone(), status: DirStatus::Failed, files: 0, detail: Some(e) });
                }
            }
        }
    }

    let entries = reregister_entries(ops, esp, &snapshot, &dirs, opts, &mut warnings);
    let uuid = handle_uuid(bundle_dir, esp.uuid.as_deref(), &snapshot, opts, &mut warnings);

    Ok(RecoveryReport { dry_run: opts.dry_run, dirs, protected_skipped, entries, uuid, warnings })
}

/// Copies `rels` of `\EFI\<dir>` from the bundle onto the ESP (temp file, hash check, rename).
fn restore_files(
    bundle_dir: &Path,
    esp_root: &Path,
    snapshot: &BootSnapshot,
    dir: &str,
    rels: &[&str],
    cancel: &AtomicBool,
) -> Result<usize, String> {
    // Defense in depth: diff_efi already skips these, and verify_backup rejects bad names.
    if is_microsoft_dir(dir) || !valid_dir_name(dir) {
        return Err("refusing to write this directory".into());
    }
    let efi_dir = snapshot.efi_dirs.iter().find(|d| d.name == dir).ok_or("directory not in the snapshot")?;
    let mut done = 0;
    for rel in rels {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let file = efi_dir.files.iter().find(|f| f.rel == *rel).ok_or_else(|| format!("{rel} not in the snapshot"))?;
        if !valid_rel_path(&file.rel) {
            return Err(format!("invalid path {rel:?}"));
        }
        let src = backup_file(bundle_dir, dir, &file.rel);
        let mut dest = esp_root.join("EFI").join(dir);
        dest.extend(file.rel.split('/'));
        fs::create_dir_all(dest.parent().expect("has a parent")).map_err(|e| format!("{rel}: {e}"))?;
        let tmp = sibling_tmp(&dest);
        let (hash, _) = integrity::copy_hashed(&src, &tmp).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("{rel}: {e}")
        })?;
        if !hash.eq_ignore_ascii_case(&file.blake3) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("{rel}: the copy on the ESP did not match its checksum"));
        }
        fs::rename(&tmp, &dest).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("{rel}: {e}")
        })?;
        done += 1;
    }
    Ok(done)
}

/// A loader path like `\EFI\ubuntu\shimx64.efi` is usable if the file is on the ESP now or is
/// part of the snapshot (so a dry run can say it would be registered).
fn loader_available(path: &str, esp_root: &Path, snapshot: &BootSnapshot, restore_failed: &[&str]) -> bool {
    let comps: Vec<&str> = path.split(['\\', '/']).filter(|c| !c.is_empty()).collect();
    let [efi, dir, rest @ ..] = comps.as_slice() else { return false };
    if !efi.eq_ignore_ascii_case("EFI") || rest.is_empty() || is_microsoft_dir(dir) {
        return false;
    }
    if restore_failed.iter().any(|f| f.eq_ignore_ascii_case(dir)) {
        return false;
    }
    let on_esp = esp_root.join("EFI").join(dir).join(rest.join("/")).is_file();
    let in_snapshot = snapshot.efi_dirs.iter().any(|d| {
        d.name.eq_ignore_ascii_case(dir) && d.files.iter().any(|f| f.rel.eq_ignore_ascii_case(&rest.join("/")))
    });
    on_esp || in_snapshot
}

fn reregister_entries(
    ops: &dyn BootOps,
    esp: &super::MountedEsp,
    snapshot: &BootSnapshot,
    dirs: &[DirAction],
    opts: &RecoverOptions,
    warnings: &mut Vec<String>,
) -> Vec<EntryAction> {
    let wanted: Vec<&BootEntry> = snapshot.boot_entries.iter().filter(|e| !e.is_windows() && e.path.is_some()).collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let current = match ops.boot_entries() {
        Ok(c) => Some(c),
        Err(e) => {
            warnings.push(format!("firmware boot entries could not be read, so none were re-registered: {e}"));
            None
        }
    };
    let failed_dirs: Vec<&str> = dirs.iter().filter(|d| d.status == DirStatus::Failed).map(|d| d.name.as_str()).collect();
    wanted
        .into_iter()
        .map(|entry| {
            let action = |status, detail: Option<String>| EntryAction {
                description: entry.description.clone(),
                path: entry.path.clone(),
                status,
                detail,
            };
            let path = entry.path.as_deref().unwrap_or_default();
            match &current {
                None => action(EntryStatus::Skipped, Some("firmware entries could not be read".into())),
                Some(cur) if cur.iter().any(|c| c.same_loader(entry)) => action(EntryStatus::Present, None),
                Some(_) if !loader_available(path, &esp.root, snapshot, &failed_dirs) => {
                    action(EntryStatus::Skipped, Some("the loader file is not on the ESP".into()))
                }
                Some(_) if opts.dry_run => action(EntryStatus::WouldRegister, None),
                Some(_) => match ops.register_entry(esp, entry) {
                    Ok(()) => action(EntryStatus::Registered, None),
                    Err(e) => {
                        warnings.push(format!("could not register boot entry \"{}\": {e}", entry.description));
                        action(EntryStatus::Failed, Some(e))
                    }
                },
            }
        })
        .collect()
}

fn handle_uuid(
    bundle_dir: &Path,
    current: Option<&str>,
    snapshot: &BootSnapshot,
    opts: &RecoverOptions,
    warnings: &mut Vec<String>,
) -> UuidReport {
    match diff::diff_uuid(snapshot.esp_uuid.as_deref(), current) {
        UuidChange::Same => UuidReport {
            old: snapshot.esp_uuid.clone(),
            new: current.map(str::to_string),
            ..Default::default()
        },
        UuidChange::Unknown => {
            warnings.push("the ESP UUID could not be compared (it was not recorded or could not be read now)".into());
            UuidReport { old: snapshot.esp_uuid.clone(), new: current.map(str::to_string), ..Default::default() }
        }
        UuidChange::Changed { old, new } => {
            warnings.push(format!(
                "The EFI partition's UUID changed from {old} to {new}. A Linux install that mounts the ESP by UUID \
                 will fail to boot (emergency mode) until /etc/fstab is updated. Run {RESCUE_SCRIPT} on the Linux system."
            ));
            let mut report = UuidReport { old: Some(old.clone()), new: Some(new.clone()), changed: true, ..Default::default() };
            match fstab::rescue_script(&old, &new) {
                Ok(script) => {
                    let path = boot_guard_dir(bundle_dir).join(RESCUE_SCRIPT);
                    report.rescue_script = Some(path.to_string_lossy().into_owned());
                    if !opts.dry_run {
                        match write_bytes_atomic(&path, script.as_bytes()) {
                            Ok(()) => report.script_written = true,
                            Err(e) => warnings.push(format!("could not write {RESCUE_SCRIPT}: {e}")),
                        }
                    }
                }
                Err(e) => warnings.push(format!("could not generate {RESCUE_SCRIPT}: {e}")),
            }
            if let Some(path) = &opts.fstab_path {
                match patch_fstab_file(path, &old, &new, opts.dry_run) {
                    Ok(r) => report.fstab = Some(r),
                    Err(e) => warnings.push(format!("{}: {e}", path.display())),
                }
            }
            report
        }
    }
}

fn patch_fstab_file(path: &Path, old: &str, new: &str, dry_run: bool) -> Result<FstabReport, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("cannot read fstab: {e}"))?;
    let patch = fstab::patch_fstab(&text, old, new)?;
    let mut written = false;
    if patch.outcome == FstabOutcome::Updated && !dry_run {
        let mut bak = path.as_os_str().to_owned();
        bak.push(".pre-pre.bak");
        let bak = PathBuf::from(bak);
        if !bak.exists() {
            fs::copy(path, &bak).map_err(|e| format!("cannot back up fstab: {e}"))?;
        }
        write_bytes_atomic(path, patch.text.as_bytes()).map_err(|e| format!("cannot write fstab: {e}"))?;
        written = true;
    }
    Ok(FstabReport {
        path: path.to_string_lossy().into_owned(),
        outcome: fstab::describe(&patch),
        changed_lines: patch.changes.len(),
        written,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::boot_guard::mock::MockBootOps;
    use crate::boot_guard::snapshot::{boot_guard_dir, take_snapshot, write_json_atomic};
    use crate::boot_guard::{EfiDir, EfiFile, PartitionInfo, PartitionKind, SNAPSHOT_FILE};

    const OLD_UUID: &str = "ABCD-1234";
    const NEW_UUID: &str = "1111-FFFF";

    fn never() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn put(root: &Path, rel: &str, data: &[u8]) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
        walkdir::WalkDir::new(root)
            .min_depth(1)
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.file_type().is_file())
            .map(|e| (e.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), fs::read(e.path()).unwrap()))
            .collect()
    }

    fn only(tree: &BTreeMap<String, Vec<u8>>, prefix: &str) -> BTreeMap<String, Vec<u8>> {
        tree.iter().filter(|(k, _)| k.starts_with(prefix)).map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    fn entry(desc: &str, path: &str) -> BootEntry {
        BootEntry { id: format!("{{{desc}}}"), description: desc.into(), path: Some(path.into()) }
    }

    /// A dual-boot machine's ESP before the format.
    fn dual_boot_esp(root: &Path) {
        put(root, "EFI/Microsoft/Boot/bootmgfw.efi", b"windows-boot-manager-OLD");
        put(root, "EFI/Boot/bootx64.efi", b"fallback-loader");
        put(root, "EFI/ubuntu/shimx64.efi", b"ubuntu-shim");
        put(root, "EFI/ubuntu/grub.cfg", b"search --fs-uuid --set=root abcd");
        put(root, "EFI/ubuntu/fonts/unicode.pf2", &vec![7u8; 70_000]);
        put(root, "EFI/fedora/shim.efi", b"fedora-shim");
    }

    fn dual_boot_ops(root: &Path) -> MockBootOps {
        let ops = MockBootOps::new(root, Some(OLD_UUID));
        *ops.entries.borrow_mut() = vec![
            entry("Windows Boot Manager", r"\EFI\Microsoft\Boot\bootmgfw.efi"),
            entry("ubuntu", r"\EFI\ubuntu\shimx64.efi"),
            entry("Fedora", r"\EFI\fedora\shim.efi"),
        ];
        ops
    }

    struct World {
        bundle: tempfile::TempDir,
        esp_before: tempfile::TempDir,
        esp_after: tempfile::TempDir,
    }

    /// Snapshot of the dual-boot ESP, plus a freshly reinstalled ESP holding only Windows.
    fn world() -> World {
        let w = World { bundle: tempfile::tempdir().unwrap(), esp_before: tempfile::tempdir().unwrap(), esp_after: tempfile::tempdir().unwrap() };
        dual_boot_esp(w.esp_before.path());
        take_snapshot(&dual_boot_ops(w.esp_before.path()), w.bundle.path(), &never()).unwrap();
        put(w.esp_after.path(), "EFI/Microsoft/Boot/bootmgfw.efi", b"windows-boot-manager-NEW");
        put(w.esp_after.path(), "EFI/Boot/bootx64.efi", b"windows-fallback");
        w
    }

    fn fresh_ops(w: &World, uuid: Option<&str>) -> MockBootOps {
        let ops = MockBootOps::new(w.esp_after.path(), uuid);
        *ops.entries.borrow_mut() = vec![entry("Windows Boot Manager", r"\EFI\Microsoft\Boot\bootmgfw.efi")];
        ops
    }

    #[test]
    fn snapshot_backs_up_linux_loaders_but_never_microsoft_or_boot() {
        let w = world();
        let snap = load_snapshot(w.bundle.path()).unwrap();
        assert_eq!(snap.linux_loaders, ["fedora", "ubuntu"]);
        assert_eq!(snap.skipped_dirs, ["Boot", "Microsoft"]);
        assert_eq!(snap.esp_uuid.as_deref(), Some(OLD_UUID));
        assert_eq!(snap.boot_entries.len(), 3);
        let ubuntu = snap.efi_dirs.iter().find(|d| d.name == "ubuntu").unwrap();
        assert_eq!(ubuntu.files.len(), 3);
        assert!(ubuntu.files.iter().any(|f| f.rel == "fonts/unicode.pf2" && f.size_bytes == 70_000));

        let backed = tree(&boot_guard_dir(w.bundle.path()));
        assert!(backed.contains_key("efi/ubuntu/grub.cfg") && backed.contains_key("efi/fedora/shim.efi"));
        assert!(backed.keys().all(|k| !k.to_lowercase().contains("microsoft") && !k.contains("efi/Boot")), "{:?}", backed.keys());
        // The ESP itself was only read.
        assert_eq!(tree(w.esp_before.path()).len(), 6);
    }

    #[test]
    fn windows_reinstall_is_repaired_without_touching_microsoft() {
        let w = world();
        let before = tree(w.esp_after.path());
        let ops = fresh_ops(&w, Some(NEW_UUID));

        let report = recover(&ops, w.bundle.path(), &RecoverOptions::default(), &never()).unwrap();

        let after = tree(w.esp_after.path());
        assert_eq!(only(&after, "EFI/Microsoft/"), only(&before, "EFI/Microsoft/"), "Windows' folder must be untouched");
        assert_eq!(only(&after, "EFI/Boot/"), only(&before, "EFI/Boot/"));
        assert_eq!(after["EFI/ubuntu/shimx64.efi"], b"ubuntu-shim");
        assert_eq!(after["EFI/ubuntu/fonts/unicode.pf2"], vec![7u8; 70_000]);
        assert_eq!(after["EFI/fedora/shim.efi"], b"fedora-shim");
        assert!(after.keys().all(|k| !k.ends_with(".pre-tmp")));

        assert_eq!(report.dirs.iter().map(|d| (d.name.as_str(), d.status, d.files)).collect::<Vec<_>>(),
            [("fedora", DirStatus::Restored, 1), ("ubuntu", DirStatus::Restored, 3)]);
        let registered: Vec<_> = ops.registered.borrow().iter().map(|e| e.description.clone()).collect();
        assert_eq!(registered, ["ubuntu", "Fedora"]);
        assert!(report.entries.iter().all(|e| e.status == EntryStatus::Registered));
        assert_eq!(ops.mounts.get(), ops.unmounts.get());
        assert!(ops.mounts.get() >= 1);
    }

    #[test]
    fn a_changed_esp_uuid_produces_the_rescue_script_and_a_clear_warning() {
        let w = world();
        let report = recover(&fresh_ops(&w, Some("1111-ffff")), w.bundle.path(), &RecoverOptions::default(), &never()).unwrap();

        assert!(report.uuid.changed);
        assert_eq!((report.uuid.old.as_deref(), report.uuid.new.as_deref()), (Some(OLD_UUID), Some(NEW_UUID)));
        assert!(report.uuid.script_written);
        let script_path = boot_guard_dir(w.bundle.path()).join("fix_fstab_uuid.sh");
        assert_eq!(report.uuid.rescue_script.as_deref(), Some(script_path.to_string_lossy().as_ref()));
        let sh = fs::read_to_string(script_path).unwrap();
        assert!(sh.contains("s/UUID=\"?ABCD-1234\"?/UUID=1111-FFFF/I"), "{sh}");
        assert!(report.warnings.iter().any(|w| w.contains("ABCD-1234") && w.contains("1111-FFFF") && w.contains("emergency mode") && w.contains("fix_fstab_uuid.sh")));
    }

    #[test]
    fn same_uuid_means_no_script_and_no_warning() {
        let w = world();
        let report = recover(&fresh_ops(&w, Some("abcd1234")), w.bundle.path(), &RecoverOptions::default(), &never()).unwrap();
        assert!(!report.uuid.changed && report.uuid.rescue_script.is_none());
        assert!(!boot_guard_dir(w.bundle.path()).join("fix_fstab_uuid.sh").exists());
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    }

    #[test]
    fn unknown_uuid_is_flagged_instead_of_guessed() {
        let w = world();
        let report = recover(&fresh_ops(&w, None), w.bundle.path(), &RecoverOptions::default(), &never()).unwrap();
        assert!(!report.uuid.changed && report.uuid.rescue_script.is_none());
        assert!(report.warnings.iter().any(|w| w.contains("could not be compared")));
    }

    #[test]
    fn an_intact_esp_is_left_completely_alone() {
        let w = world();
        let ops = dual_boot_ops(w.esp_before.path()); // the original ESP, still dual-boot
        let before = tree(w.esp_before.path());

        let report = recover(&ops, w.bundle.path(), &RecoverOptions::default(), &never()).unwrap();
        assert_eq!(tree(w.esp_before.path()), before);
        assert!(report.dirs.iter().all(|d| d.status == DirStatus::Intact));
        assert!(report.entries.iter().all(|e| e.status == EntryStatus::Present));
        assert!(ops.registered.borrow().is_empty());
        assert!(!report.uuid.changed);
    }

    #[test]
    fn only_overwritten_files_are_put_back() {
        let w = world();
        let ops = dual_boot_ops(w.esp_before.path());
        put(w.esp_before.path(), "EFI/ubuntu/shimx64.efi", b"replaced by something else");
        fs::remove_file(w.esp_before.path().join("EFI/fedora/shim.efi")).unwrap();

        let report = recover(&ops, w.bundle.path(), &RecoverOptions::default(), &never()).unwrap();
        let t = tree(w.esp_before.path());
        assert_eq!(t["EFI/ubuntu/shimx64.efi"], b"ubuntu-shim");
        assert_eq!(t["EFI/fedora/shim.efi"], b"fedora-shim");
        assert_eq!(t["EFI/Microsoft/Boot/bootmgfw.efi"], b"windows-boot-manager-OLD");
        let ubuntu = report.dirs.iter().find(|d| d.name == "ubuntu").unwrap();
        assert_eq!((ubuntu.status, ubuntu.files), (DirStatus::Restored, 1));
    }

    #[test]
    fn dry_run_changes_nothing_anywhere_and_reports_what_would_happen() {
        let w = world();
        let ops = fresh_ops(&w, Some(NEW_UUID));
        let (esp_before, bundle_before) = (tree(w.esp_after.path()), tree(w.bundle.path()));
        let fstab = w.bundle.path().join("fstab-copy");
        fs::write(&fstab, "UUID=ABCD-1234 /boot/efi vfat defaults 0 2\n").unwrap();

        let opts = RecoverOptions { dry_run: true, fstab_path: Some(fstab.clone()) };
        let report = recover(&ops, w.bundle.path(), &opts, &never()).unwrap();

        assert!(report.dry_run);
        assert_eq!(tree(w.esp_after.path()), esp_before);
        assert_eq!(tree(w.bundle.path()).keys().filter(|k| *k != "fstab-copy").count(), bundle_before.len());
        assert!(ops.registered.borrow().is_empty());
        assert_eq!(fs::read_to_string(&fstab).unwrap(), "UUID=ABCD-1234 /boot/efi vfat defaults 0 2\n");
        assert!(!fstab.with_extension("pre-pre.bak").exists());
        assert!(report.dirs.iter().all(|d| d.status == DirStatus::WouldRestore));
        assert!(report.entries.iter().all(|e| e.status == EntryStatus::WouldRegister));
        assert!(report.uuid.changed && !report.uuid.script_written && report.uuid.rescue_script.is_some());
        let f = report.uuid.fstab.unwrap();
        assert_eq!((f.changed_lines, f.written), (1, false));
    }

    #[test]
    fn fstab_patch_touches_only_the_esp_line_and_keeps_a_backup() {
        let w = world();
        let fstab = w.bundle.path().join("fstab");
        let original = "UUID=3f2504e0-4f89-11d3-9a0c-0305e82c3301 / ext4 defaults 0 1\nUUID=9c858901-8a57-4791-81fe-4c455b099bc9 /home btrfs subvol=@home 0 2\nUUID=abcd-1234 /boot/efi vfat umask=0077 0 2\n";
        fs::write(&fstab, original).unwrap();

        let opts = RecoverOptions { dry_run: false, fstab_path: Some(fstab.clone()) };
        let report = recover(&fresh_ops(&w, Some(NEW_UUID)), w.bundle.path(), &opts, &never()).unwrap();

        let patched = fs::read_to_string(&fstab).unwrap();
        let lines: Vec<&str> = patched.lines().collect();
        assert_eq!(lines[0], original.lines().next().unwrap());
        assert_eq!(lines[1], original.lines().nth(1).unwrap());
        assert_eq!(lines[2], "UUID=1111-FFFF /boot/efi vfat umask=0077 0 2");
        assert_eq!(fs::read_to_string(w.bundle.path().join("fstab.pre-pre.bak")).unwrap(), original);
        assert!(report.uuid.fstab.unwrap().written);
    }

    #[test]
    fn a_tampered_snapshot_cannot_make_restore_write_into_microsoft() {
        let w = world();
        // Add a "MICROSOFT" directory (FAT ignores case, so it IS \EFI\Microsoft) with a valid backup file.
        let mut snap = load_snapshot(w.bundle.path()).unwrap();
        let bytes = b"evil bootmgfw";
        let evil = backup_file(w.bundle.path(), "MICROSOFT", "Boot/bootmgfw.efi");
        fs::create_dir_all(evil.parent().unwrap()).unwrap();
        fs::write(&evil, bytes).unwrap();
        snap.efi_dirs.push(EfiDir {
            name: "MICROSOFT".into(),
            files: vec![EfiFile { rel: "Boot/bootmgfw.efi".into(), size_bytes: bytes.len() as u64, blake3: blake3::hash(bytes).to_hex().to_string() }],
        });
        write_json_atomic(&boot_guard_dir(w.bundle.path()).join(SNAPSHOT_FILE), &snap).unwrap();

        let before = tree(w.esp_after.path());
        let report = recover(&fresh_ops(&w, Some(OLD_UUID)), w.bundle.path(), &RecoverOptions::default(), &never()).unwrap();
        let after = tree(w.esp_after.path());
        assert_eq!(only(&after, "EFI/Microsoft/"), only(&before, "EFI/Microsoft/"));
        assert_eq!(after["EFI/Microsoft/Boot/bootmgfw.efi"], b"windows-boot-manager-NEW");
        assert_eq!(report.protected_skipped, ["MICROSOFT"]);
        assert!(report.dirs.iter().all(|d| !is_microsoft_dir(&d.name)));
        assert!(after.contains_key("EFI/ubuntu/shimx64.efi"), "legitimate directories still restored");
    }

    #[test]
    fn path_traversal_in_a_snapshot_aborts_before_the_esp_is_touched() {
        let w = world();
        let mut snap = load_snapshot(w.bundle.path()).unwrap();
        snap.efi_dirs[0].files[0].rel = "../../Microsoft/Boot/bootmgfw.efi".into();
        write_json_atomic(&boot_guard_dir(w.bundle.path()).join(SNAPSHOT_FILE), &snap).unwrap();

        let ops = fresh_ops(&w, Some(NEW_UUID));
        let before = tree(w.esp_after.path());
        let err = recover(&ops, w.bundle.path(), &RecoverOptions::default(), &never()).unwrap_err();
        assert!(err.contains("ESP was not touched") && err.contains("invalid file path"), "{err}");
        assert_eq!(tree(w.esp_after.path()), before);
        assert_eq!(ops.mounts.get(), 0, "the ESP must not even be mounted");

        let mut snap = load_snapshot(w.bundle.path()).unwrap();
        snap.efi_dirs[0].name = "../escape".into();
        write_json_atomic(&boot_guard_dir(w.bundle.path()).join(SNAPSHOT_FILE), &snap).unwrap();
        assert!(recover(&ops, w.bundle.path(), &RecoverOptions::default(), &never()).unwrap_err().contains("invalid directory name"));

        // "Microsoft." (Windows ignores the trailing dot) is not even a valid name: abort.
        snap.efi_dirs[0].name = "Microsoft.".into();
        snap.efi_dirs[0].files[0].rel = "x.efi".into();
        write_json_atomic(&boot_guard_dir(w.bundle.path()).join(SNAPSHOT_FILE), &snap).unwrap();
        assert!(recover(&ops, w.bundle.path(), &RecoverOptions::default(), &never()).is_err());
        assert_eq!(tree(w.esp_after.path()), before);
    }

    #[test]
    fn a_corrupted_backup_file_aborts_with_its_name() {
        let w = world();
        let f = backup_file(w.bundle.path(), "ubuntu", "grub.cfg");
        fs::write(&f, b"search --fs-uuid --set=root abcX").unwrap(); // same length
        let ops = fresh_ops(&w, Some(NEW_UUID));
        let before = tree(w.esp_after.path());
        let err = recover(&ops, w.bundle.path(), &RecoverOptions::default(), &never()).unwrap_err();
        assert!(err.contains("grub.cfg: blake3 mismatch"), "{err}");
        assert_eq!(tree(w.esp_after.path()), before);
        assert_eq!(ops.mounts.get(), 0);
    }

    #[test]
    fn failures_are_reported_and_the_esp_is_always_unmounted() {
        let w = world();
        let mut ops = fresh_ops(&w, Some(NEW_UUID));
        ops.fail_register = true;
        let report = recover(&ops, w.bundle.path(), &RecoverOptions::default(), &never()).unwrap();
        assert!(report.entries.iter().all(|e| e.status == EntryStatus::Failed));
        assert!(report.warnings.iter().any(|w| w.contains("could not register boot entry")));
        assert_eq!((ops.mounts.get(), ops.unmounts.get()), (1, 1));
        // Files were still restored even though registration failed.
        assert!(w.esp_after.path().join("EFI/ubuntu/shimx64.efi").is_file());

        let mut ops = fresh_ops(&w, Some(NEW_UUID));
        ops.fail_mount = true;
        let err = recover(&ops, w.bundle.path(), &RecoverOptions::default(), &never()).unwrap_err();
        assert!(err.contains("cannot reach the EFI System Partition"), "{err}");
        assert_eq!(ops.unmounts.get(), 0);
    }

    #[test]
    fn unreadable_firmware_entries_skip_registration_instead_of_duplicating_it() {
        let w = world();
        let mut ops = fresh_ops(&w, Some(NEW_UUID));
        ops.fail_entries = true;
        let report = recover(&ops, w.bundle.path(), &RecoverOptions::default(), &never()).unwrap();
        assert!(ops.registered.borrow().is_empty());
        assert!(report.entries.iter().all(|e| e.status == EntryStatus::Skipped));
        assert!(report.warnings.iter().any(|w| w.contains("could not be read")));
    }

    #[test]
    fn windows_only_machine_yields_an_empty_but_valid_snapshot() {
        let bundle = tempfile::tempdir().unwrap();
        let esp = tempfile::tempdir().unwrap();
        put(esp.path(), "EFI/Microsoft/Boot/bootmgfw.efi", b"w");
        let mut ops = MockBootOps::new(esp.path(), Some(OLD_UUID));
        ops.partitions = vec![PartitionInfo { disk: 0, number: 1, kind: PartitionKind::Esp, size_bytes: 100, filesystem: Some("FAT32".into()), fs_uuid: Some(OLD_UUID.into()), label: None }];
        let snap = take_snapshot(&ops, bundle.path(), &never()).unwrap();
        assert!(snap.efi_dirs.is_empty() && snap.linux_loaders.is_empty());
        assert_eq!(snap.partitions.len(), 1);
        let report = recover(&ops, bundle.path(), &RecoverOptions::default(), &never()).unwrap();
        assert!(report.dirs.is_empty() && report.entries.is_empty());
    }

    #[test]
    fn failed_snapshot_leaves_no_partial_boot_guard_folder() {
        let bundle = tempfile::tempdir().unwrap();
        let mut ops = MockBootOps::new(bundle.path(), None);
        ops.fail_mount = true;
        assert!(take_snapshot(&ops, bundle.path(), &never()).is_err());
        assert!(!boot_guard_dir(bundle.path()).exists());
    }
}
