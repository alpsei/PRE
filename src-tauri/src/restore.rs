//! Post-format restore (ADL-0007): detect backups, verify every blob before anything is changed,
//! reinstall apps once per winget id, then extract profiles and user data to their locations.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::backup::{LEGACY_DIR_NAME, is_within};
use crate::compressor::{self, CANCELLED};
use crate::manifest::{BackupManifest, BlobPart, BlobSummary, MANIFEST_VERSION_BUNDLE, SUPPORTED_VERSIONS};
use crate::recovery::bundle::{self, BUNDLE_DIR_NAME};
use crate::recovery::integrity::{self, Expected};
use crate::models::{
    BackupSummary, DetectedBackups, DriveKind, InstallResult, InstallStatus, ItemResult, ItemStatus, PlannedInstall,
    RestoreItem, RestoreItemKind, RestorePhase, RestorePlan, RestoreProgress, RestoreReport, RestoreRequest,
};
use crate::migrate::packages::Pm;
use crate::storage;

/// Env vars a manifest `config_path` may start with (all per-user locations).
const PROFILE_VARS: &[&str] = &["APPDATA", "LOCALAPPDATA", "USERPROFILE"];
/// Restores never write below these, whatever the manifest says.
const PROTECTED_VARS: &[&str] = &["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"];
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// App installation backend; `Winget` in the app, a fake in tests.
pub trait Installer {
    /// Installer version, or why it can't be used.
    fn version(&self) -> Result<String, String>;
    fn install(&self, id: &str) -> (InstallStatus, String);

    /// How many packages of manager `pm` one [`Installer::install_batch`] call takes. winget installs
    /// one package per command, so the default is 1 and progress is reported after every package.
    fn max_batch(&self, _pm: Pm) -> usize {
        1
    }

    /// Installs `ids` (at most `max_batch`) with package manager `pm`, one result per id in order.
    /// The default runs [`Installer::install`] for winget ids and reports every other manager as
    /// unsupported; a Linux installer overrides it to install a whole batch with one command.
    fn install_batch(&self, pm: Pm, ids: &[String]) -> Vec<(InstallStatus, String)> {
        ids.iter()
            .map(|id| match pm {
                Pm::Winget => self.install(id),
                other => (InstallStatus::Failed, format!("{other:?} packages cannot be installed by this installer")),
            })
            .collect()
    }

    /// Downloads and silently runs a recorded installer (`direct_url`, ADL-0015). Only Windows
    /// installers do; everything else reports it as unsupported.
    fn install_direct(&self, _url: &str, _silent_args: Option<&str>) -> (InstallStatus, String) {
        (InstallStatus::Failed, "direct installer downloads are not supported on this system".into())
    }
}

pub struct Winget;

impl Installer for Winget {
    fn version(&self) -> Result<String, String> {
        let out = hidden_command("winget").arg("--version").output().map_err(|e| {
            format!("winget is not available ({e}); install \"App Installer\" from the Microsoft Store")
        })?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            Err("winget is not working; update \"App Installer\" from the Microsoft Store".into())
        }
    }

    fn install(&self, id: &str) -> (InstallStatus, String) {
        let out = hidden_command("winget")
            .args(["install", "--id", id, "--exact", "--source", "winget", "--silent"])
            .args(["--accept-source-agreements", "--accept-package-agreements"])
            .output();
        match out {
            Ok(o) => {
                let text = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
                classify_winget(o.status.code(), &text)
            }
            Err(e) => (InstallStatus::Failed, format!("could not start winget: {e}")),
        }
    }

    fn install_batch(&self, pm: Pm, ids: &[String]) -> Vec<(InstallStatus, String)> {
        match pm {
            Pm::Winget => ids.iter().map(|id| self.install(id)).collect(),
            Pm::Scoop => crate::pkgsource::install_scoop(ids),
            Pm::Choco => crate::pkgsource::install_choco(ids),
            other => ids.iter().map(|_| (InstallStatus::Failed, format!("{other:?} packages cannot be installed by this installer"))).collect(),
        }
    }

    fn install_direct(&self, url: &str, silent_args: Option<&str>) -> (InstallStatus, String) {
        crate::pkgsource::install_direct_real(url, silent_args)
    }
}

// ---- Detection --------------------------------------------------------------

/// Finds backups on local drives plus the one this process was launched with (if any).
pub fn detect_backups() -> DetectedBackups {
    let launch = launch_backup_dir();
    // Each drive is searched on its own bounded thread, so a stalled USB drive costs at most
    // the timeout and never hides the backups on the other drives.
    let searches = storage::list_drives()
        .into_iter()
        .filter(|d| d.ready && !matches!(d.kind, DriveKind::Network))
        .map(|d| {
            // `\PRE_RECOVERY\` bundles first, then folders of legacy `PostFormatBackup\<stamp>` backups.
            let roots = [Path::new(&d.root).join(BUNDLE_DIR_NAME), Path::new(&d.root).join(LEGACY_DIR_NAME)];
            Box::new(move || {
                let mut found = Vec::new();
                for root in &roots {
                    collect_backup_dirs(root, &mut found);
                }
                found
            }) as Box<dyn FnOnce() -> Vec<PathBuf> + Send>
        })
        .collect();
    let mut dirs: Vec<PathBuf> = storage::run_bounded(searches, storage::PROBE_TIMEOUT).into_iter().flatten().flatten().collect();
    dirs.extend(launch.clone());
    let mut seen = HashSet::new();
    dirs.retain(|d| seen.insert(d.to_string_lossy().to_lowercase()));

    let mut backups: Vec<_> = dirs.iter().map(|d| summarize(d)).collect();
    backups.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    DetectedBackups {
        launch_backup: launch.map(|p| p.to_string_lossy().into_owned()),
        backups,
    }
}

/// `agent.exe [--restore] <backup dir | PRE_RECOVERY dir | PostFormatBackup dir | manifest>`, else a
/// backup next to the exe (the agent is copied into `<drive>\PRE_RECOVERY\`, or, in legacy backups,
/// `<drive>\PostFormatBackup\`).
fn launch_backup_dir() -> Option<PathBuf> {
    std::env::args_os()
        .skip(1)
        .filter(|a| a.to_str() != Some("--restore"))
        .find_map(|a| resolve_backup_path(Path::new(&a)))
        .or_else(|| resolve_backup_path(std::env::current_exe().ok()?.parent()?))
}

/// A manifest file, a backup folder, or a folder of backups (newest wins).
pub(crate) fn resolve_backup_path(p: &Path) -> Option<PathBuf> {
    if p.is_file() {
        return p
            .file_name()
            .is_some_and(bundle::is_manifest_name)
            .then(|| p.parent().map(Path::to_path_buf))
            .flatten();
    }
    let mut found = Vec::new();
    collect_backup_dirs(p, &mut found);
    found.into_iter().max_by_key(|d| d.file_name().map(|n| n.to_os_string()))
}

pub(crate) fn collect_backup_dirs(root: &Path, out: &mut Vec<PathBuf>) {
    if bundle::manifest_path(root).is_some() {
        out.push(root.to_path_buf());
        return;
    }
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if bundle::manifest_path(&path).is_some() {
            out.push(path);
        }
    }
}

fn summarize(dir: &Path) -> BackupSummary {
    let mut summary = BackupSummary {
        backup_dir: dir.to_string_lossy().into_owned(),
        created_at: None,
        app_count: 0,
        data_count: 0,
        original_bytes: 0,
        compressed_bytes: 0,
        error: None,
    };
    match load_manifest(dir) {
        Ok(m) => {
            let stats: Vec<&BlobSummary> =
                m.apps.iter().map(|a| &a.stats).chain(m.custom_paths.iter().map(|c| &c.stats)).collect();
            summary.created_at = Some(m.created_at);
            summary.app_count = m.apps.len();
            summary.data_count = m.custom_paths.len();
            summary.original_bytes = stats.iter().map(|s| s.original_size_bytes).sum();
            summary.compressed_bytes = stats.iter().map(|s| s.compressed_size_bytes).sum();
        }
        Err(e) => summary.error = Some(e),
    }
    summary
}

pub(crate) fn load_manifest(dir: &Path) -> Result<BackupManifest, String> {
    let path = bundle::manifest_path(dir).unwrap_or_else(|| dir.join(crate::manifest::MANIFEST_FILE));
    let bytes = fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let manifest: BackupManifest =
        serde_json::from_slice(&bytes).map_err(|e| format!("{} is not a valid manifest: {e}", path.display()))?;
    if !SUPPORTED_VERSIONS.contains(&manifest.manifest_version.as_str()) {
        return Err(format!(
            "unsupported manifest version {} (this agent reads {}); update the agent",
            manifest.manifest_version,
            SUPPORTED_VERSIONS.join(", ")
        ));
    }
    Ok(manifest)
}

// ---- Plan & verification ----------------------------------------------------

/// Resolves every target and fully decodes every blob (checksum, structure, entry paths, counts)
/// without writing anything. Restore refuses to start while `problems` is non-empty.
pub fn plan_restore(
    req: &RestoreRequest,
    installer: &dyn Installer,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(RestoreProgress),
) -> Result<RestorePlan, String> {
    // Accept a backup folder, a manifest path, or a PostFormatBackup folder (newest backup).
    let dir = resolve_backup_path(Path::new(&req.backup_dir)).unwrap_or_else(|| PathBuf::from(&req.backup_dir));
    let manifest = load_manifest(&dir)?;
    let blobs = bundle::blob_root(&dir);
    let strict_hashes = manifest.manifest_version == MANIFEST_VERSION_BUNDLE;
    let sandbox = req.sandbox_root.as_deref().map(PathBuf::from);
    let current_profile = std::env::var_os("USERPROFILE").map(PathBuf::from);

    let mut items = Vec::new();
    for app in &manifest.apps {
        if let (Some(blob), Some(template)) = (&app.blob_file, &app.config_path) {
            let target = resolve_template(template);
            items.push(new_item(RestoreItemKind::App, &app.name, blob, target, &app.stats, sandbox.as_deref()));
        }
    }
    for data in &manifest.custom_paths {
        let target = remap_profile(
            Path::new(&data.original_path),
            manifest.user_profile.as_deref(),
            current_profile.as_deref(),
        );
        items.push(new_item(
            RestoreItemKind::Custom,
            &data.original_path,
            &data.blob_file,
            Ok(target),
            &data.stats,
            sandbox.as_deref(),
        ));
    }

    let mut progress = RestoreProgress {
        phase: RestorePhase::Verifying,
        step: 0,
        total_steps: items.len(),
        label: String::new(),
        bytes_done: 0,
        bytes_total: items.iter().map(|i| i.original_bytes).sum(),
    };
    for (i, item) in items.iter_mut().enumerate() {
        progress.step = i;
        progress.label = item.label.clone();
        emit(progress.clone());
        if item.problem.is_some() {
            continue;
        }
        // Cheap checks first: a blob whose files are missing or cut short (a partial copy to or from
        // a USB stick) is reported by name instead of as an opaque decode failure.
        if let Some(problem) = check_blob_files(&blobs, &item.blob_file, &item.parts) {
            item.problem = Some(problem);
            continue;
        }
        // blake3 first: it names the exact damaged chunk, which a zstd error at the end of a
        // multi-GB stream cannot. Bundles (2.0) must carry checksums; legacy backups have none.
        match check_chunk_hashes(&blobs, item, strict_hashes, cancel) {
            Ok(None) => {}
            Ok(Some(problem)) => {
                item.problem = Some(problem);
                continue;
            }
            Err(_) => return Err(CANCELLED.into()),
        }
        let mut last_emit = Instant::now();
        let checked = compressor::verify_blob(
            &compressor::part_paths(&blobs, &item.blob_file, &item.parts),
            Some(Path::new(&item.target_path)),
            cancel,
            &mut |n| {
                progress.bytes_done += n;
                if last_emit.elapsed() >= PROGRESS_INTERVAL {
                    last_emit = Instant::now();
                    emit(progress.clone());
                }
            },
        );
        match checked {
            Ok(s) if s.files == item.file_count && s.bytes == item.original_bytes => {
                item.verified = true;
                item.existing_files = s.existing;
            }
            Ok(s) => {
                item.problem = Some(format!(
                    "blob holds {} files / {} bytes but the manifest expects {} / {}",
                    s.files, s.bytes, item.file_count, item.original_bytes
                ))
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(CANCELLED.into()),
            Err(e) => item.problem = Some(format!("blob failed verification: {e}")),
        }
    }

    let mut problems: Vec<String> = items
        .iter()
        .filter_map(|i| i.problem.as_ref().map(|p| format!("{}: {p}", i.label)))
        .collect();

    // One install per winget id, even when an app has several profile entries.
    let mut installs: Vec<PlannedInstall> = Vec::new();
    let mut manual_apps: Vec<String> = Vec::new();
    let mut portable_apps: Vec<String> = Vec::new();
    for app in &manifest.apps {
        if app.is_portable() {
            if !portable_apps.contains(&app.name) {
                portable_apps.push(app.name.clone());
            }
            continue;
        }
        let spec = app.spec();
        if let Some(id) = app.id.as_deref().filter(|id| !is_valid_winget_id(id)) {
            problems.push(format!("{}: invalid winget id {id:?}", app.name));
        } else if !spec.has_any() && spec.direct.is_none() {
            if !manual_apps.contains(&app.name) {
                manual_apps.push(app.name.clone());
            }
        } else {
            let key = spec.display_id(&app.name);
            match installs.iter_mut().find(|p| p.id.eq_ignore_ascii_case(&key)) {
                Some(planned) if !planned.names.contains(&app.name) => planned.names.push(app.name.clone()),
                Some(_) => {}
                None => installs.push(PlannedInstall { id: key, names: vec![app.name.clone()], source: spec.primary(), spec }),
            }
        }
    }

    let mut winget_version = None;
    if req.install_apps && installs.iter().any(|p| p.spec.winget.is_some()) {
        match installer.version() {
            Ok(v) => winget_version = Some(v),
            Err(e) => problems.push(format!("{e} (untick \"Install apps\" to restore files only)")),
        }
    }

    Ok(RestorePlan {
        backup_dir: dir.to_string_lossy().into_owned(),
        created_at: manifest.created_at,
        items,
        installs,
        portable_apps,
        manual_apps,
        winget_version,
        problems,
    })
}

/// Verifies first (nothing is changed if any check fails), installs apps, then extracts every blob.
/// Apps are installed before extraction so restored configs replace installer defaults.
pub fn run_restore(
    req: &RestoreRequest,
    installer: &dyn Installer,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(RestoreProgress),
) -> Result<RestoreReport, String> {
    let plan = plan_restore(req, installer, cancel, emit)?;
    if !plan.problems.is_empty() {
        return Err(format!("Restore blocked, nothing was changed:\n{}", plan.problems.join("\n")));
    }
    if req.dry_run {
        return Ok(dry_run_report(req, plan));
    }

    let blobs = bundle::blob_root(Path::new(&plan.backup_dir));
    let mut progress = RestoreProgress {
        phase: RestorePhase::Installing,
        step: 0,
        total_steps: plan.installs.len() + plan.items.len(),
        label: String::new(),
        bytes_done: 0,
        bytes_total: plan.items.iter().map(|i| i.original_bytes).sum(),
    };

    let mut installs = Vec::new();
    let mut manual_apps = plan.manual_apps.clone();
    for (i, planned) in plan.installs.iter().enumerate() {
        let name = planned.names.join(", ");
        if !req.install_apps {
            installs.push(InstallResult {
                id: planned.id.clone(),
                name,
                status: InstallStatus::Skipped,
                detail: "app installation turned off".into(),
            });
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        progress.step = i;
        progress.label = name.clone();
        emit(progress.clone());
        // winget first, then scoop, then chocolatey, then a recorded direct download (ADL-0015).
        let chain = crate::pkgsource::run_chain(installer, &planned.spec);
        if matches!(chain.status, InstallStatus::NotFound | InstallStatus::Failed) {
            for n in &planned.names {
                if !manual_apps.contains(n) {
                    manual_apps.push(n.clone());
                }
            }
        }
        installs.push(InstallResult { id: planned.id.clone(), name, status: chain.status, detail: chain.detail });
    }
    installs.extend(plan.portable_apps.iter().map(|name| portable_result(name)));

    progress.phase = RestorePhase::Extracting;
    let mut items = Vec::new();
    for (i, item) in plan.items.iter().enumerate() {
        progress.step = plan.installs.len() + i;
        progress.label = item.label.clone();
        emit(progress.clone());
        let mut last_emit = Instant::now();
        let extracted = compressor::extract_blob(
            &compressor::part_paths(&blobs, &item.blob_file, &item.parts),
            Path::new(&item.target_path),
            req.overwrite_existing,
            cancel,
            &mut |n| {
                progress.bytes_done += n;
                if last_emit.elapsed() >= PROGRESS_INTERVAL {
                    last_emit = Instant::now();
                    emit(progress.clone());
                }
            },
        );
        let (status, files_written, files_kept, detail) = match extracted {
            Ok(s) => (ItemStatus::Restored, s.files - s.kept, s.kept, String::new()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(CANCELLED.into()),
            Err(e) => (
                ItemStatus::Failed,
                0,
                0,
                format!("{e}. If the app is running (installers often start it), close it and restore again with \"Install apps\" off."),
            ),
        };
        items.push(ItemResult {
            label: item.label.clone(),
            target_path: item.target_path.clone(),
            status,
            files_written,
            files_kept,
            detail,
        });
    }

    Ok(RestoreReport { dry_run: false, installs, items, manual_apps })
}

fn portable_result(name: &str) -> InstallResult {
    InstallResult {
        id: name.to_string(),
        name: name.to_string(),
        status: InstallStatus::Portable,
        detail: "portable app: its folder comes back with the files, nothing to install".into(),
    }
}

/// The commands the chain would run, in order.
fn dry_run_detail(p: &PlannedInstall) -> String {
    let mut parts: Vec<String> = p
        .spec
        .steps()
        .iter()
        .map(|(pm, id)| match pm {
            Pm::Winget => format!("winget install --id {id} --exact --source winget --silent"),
            Pm::Scoop => format!("scoop install {id}"),
            Pm::Choco => format!("choco install {id} -y"),
            _ => id.clone(),
        })
        .collect();
    if p.spec.direct.is_some() {
        parts.push("recorded direct installer download".into());
    }
    parts.join("  ->  ")
}

fn dry_run_report(req: &RestoreRequest, plan: RestorePlan) -> RestoreReport {
    let installs: Vec<InstallResult> = plan
        .installs
        .iter()
        .map(|p| InstallResult {
            id: p.id.clone(),
            name: p.names.join(", "),
            status: if req.install_apps { InstallStatus::Planned } else { InstallStatus::Skipped },
            detail: if req.install_apps {
                dry_run_detail(p)
            } else {
                "app installation turned off".into()
            },
        })
        .chain(plan.portable_apps.iter().map(|n| portable_result(n)))
        .collect();
    let items = plan
        .items
        .iter()
        .map(|i| {
            let kept = if req.overwrite_existing { 0 } else { i.existing_files };
            ItemResult {
                label: i.label.clone(),
                target_path: i.target_path.clone(),
                status: ItemStatus::Planned,
                files_written: i.file_count - kept,
                files_kept: kept,
                detail: format!(
                    "{} existing file(s) would be {}",
                    i.existing_files,
                    if req.overwrite_existing { "overwritten" } else { "kept" }
                ),
            }
        })
        .collect();
    RestoreReport { dry_run: true, installs, items, manual_apps: plan.manual_apps }
}

fn new_item(
    kind: RestoreItemKind,
    label: &str,
    blob_file: &str,
    target: Result<PathBuf, String>,
    stats: &BlobSummary,
    sandbox: Option<&Path>,
) -> RestoreItem {
    let checked = target.and_then(|t| {
        validate_target(&t)?;
        if !is_plain_blob_name(blob_file) {
            return Err(format!("invalid blob file name {blob_file:?}"));
        }
        validate_parts(blob_file, &stats.blob_parts)?;
        Ok(match sandbox {
            Some(root) => sandbox_path(root, &t),
            None => t,
        })
    });
    let (target_path, problem) = match checked {
        Ok(t) => (t.to_string_lossy().into_owned(), None),
        Err(e) => (String::new(), Some(e)),
    };
    RestoreItem {
        kind,
        label: label.to_string(),
        blob_file: blob_file.to_string(),
        target_path,
        file_count: stats.file_count,
        original_bytes: stats.original_size_bytes,
        parts: stats.blob_parts.clone(),
        blake3: stats.blake3.clone(),
        verified: false,
        existing_files: 0,
        problem,
    }
}

/// Compares each file of the blob with its recorded blake3. `Ok(None)` = all match (or, for a
/// legacy backup, nothing recorded); `Ok(Some(problem))` names the damaged chunk(s); `Err` = cancelled.
fn check_chunk_hashes(
    blobs: &Path,
    item: &RestoreItem,
    strict: bool,
    cancel: &AtomicBool,
) -> io::Result<Option<String>> {
    let mut expected = Vec::new();
    let mut missing = Vec::new();
    if item.parts.is_empty() {
        match &item.blake3 {
            Some(hash) => {
                let path = blobs.join(&item.blob_file);
                let size_bytes = fs::metadata(&path).map_or(0, |m| m.len());
                expected.push(Expected { path, size_bytes, blake3: hash.clone() });
            }
            None => missing.push(item.blob_file.clone()),
        }
    }
    for part in &item.parts {
        match &part.blake3 {
            Some(hash) => expected.push(Expected {
                path: blobs.join(&part.file),
                size_bytes: part.size_bytes,
                blake3: hash.clone(),
            }),
            None => missing.push(part.file.clone()),
        }
    }
    if strict && !missing.is_empty() {
        return Ok(Some(format!("the manifest records no checksum for {}", missing.join(", "))));
    }
    let problems = integrity::verify_files(&expected, cancel)?;
    Ok((!problems.is_empty()).then(|| problems.join("; ")))
}

/// A split blob's files must be exactly `<blob_file>.part1`, `.part2`, ... in order. Anything else
/// (other names, gaps, paths) is rejected, which also keeps manifest-supplied names inside the
/// backup folder.
pub(crate) fn validate_parts(blob_file: &str, parts: &[BlobPart]) -> Result<(), String> {
    for (i, part) in parts.iter().enumerate() {
        let expected = format!("{blob_file}.part{}", i + 1);
        if part.file != expected {
            return Err(format!("unexpected blob part {:?}, expected {expected:?}", part.file));
        }
    }
    Ok(())
}

/// Checks that every file of the blob exists and (for split blobs) has the recorded size.
/// Returns a description of the first problem.
pub(crate) fn check_blob_files(dir: &Path, blob_file: &str, parts: &[BlobPart]) -> Option<String> {
    if parts.is_empty() {
        return match fs::metadata(dir.join(blob_file)) {
            Ok(m) if m.is_file() => None,
            Ok(_) => Some(format!("{blob_file} is not a file")),
            Err(e) => Some(format!("blob file {blob_file} is missing or unreadable: {e}")),
        };
    }
    for part in parts {
        match fs::metadata(dir.join(&part.file)) {
            Ok(m) if m.is_file() && m.len() == part.size_bytes => {}
            Ok(m) if m.is_file() => {
                return Some(format!(
                    "{} is {} bytes but the manifest records {}: the copy is incomplete",
                    part.file,
                    m.len(),
                    part.size_bytes
                ));
            }
            Ok(_) => return Some(format!("{} is not a file", part.file)),
            Err(e) => {
                return Some(format!(
                    "part {} of {blob_file} is missing ({e}); copy all {} parts of this blob",
                    part.file,
                    parts.len()
                ));
            }
        }
    }
    None
}

// ---- Path rules -------------------------------------------------------------

/// Expands `%APPDATA%\...`, `%LOCALAPPDATA%\...` or `%USERPROFILE%\...` for the *current* user.
/// Anything else (other variables, `..`, nested `%`) is rejected.
pub(crate) fn resolve_template(template: &str) -> Result<PathBuf, String> {
    let bad = || format!("unsupported config path {template:?}");
    let (var, tail) = template.strip_prefix('%').and_then(|r| r.split_once('%')).ok_or_else(bad)?;
    if !PROFILE_VARS.iter().any(|v| v.eq_ignore_ascii_case(var)) {
        return Err(bad());
    }
    if !tail.is_empty() && !tail.starts_with('\\') {
        return Err(bad());
    }
    let tail = tail.trim_start_matches('\\');
    if tail.contains('%') || Path::new(tail).components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(bad());
    }
    let base = std::env::var_os(var).ok_or_else(|| format!("%{var}% is not set for this user"))?;
    Ok(PathBuf::from(base).join(tail))
}

pub(crate) fn validate_target(path: &Path) -> Result<(), String> {
    let absolute = matches!(path.components().next(), Some(Component::Prefix(_))) && path.has_root();
    if !absolute || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("target {} is not a plain absolute path", path.display()));
    }
    for var in PROTECTED_VARS {
        if let Some(base) = std::env::var_os(var) {
            if is_within(path, Path::new(&base)) {
                return Err(format!("refusing to write into {}", Path::new(&base).display()));
            }
        }
    }
    Ok(())
}

/// Moves a custom path from the old user profile onto the current one
/// (e.g. `C:\Users\Old\Desktop\x` -> `C:\Users\New\Desktop\x`). Paths outside the profile are kept.
pub(crate) fn remap_profile(original: &Path, old_profile: Option<&str>, current: Option<&Path>) -> PathBuf {
    let Some(current) = current else {
        return original.to_path_buf();
    };
    let depth = match old_profile {
        Some(old) => is_within(original, Path::new(old)).then(|| Path::new(old).components().count()),
        None => legacy_profile_depth(original),
    };
    match depth {
        Some(n) => current.join(original.components().skip(n).collect::<PathBuf>()),
        None => original.to_path_buf(),
    }
}

/// Manifests without `user_profile`: treat `X:\Users\<name>\` as the old profile.
fn legacy_profile_depth(path: &Path) -> Option<usize> {
    let parts: Vec<_> = path.components().collect();
    let name = |i: usize| parts.get(i).map(|c| c.as_os_str().to_string_lossy().to_lowercase());
    let is_profile = matches!(parts.first(), Some(Component::Prefix(_)))
        && name(2).as_deref() == Some("users")
        && !matches!(name(3).as_deref(), None | Some("public") | Some("default"));
    is_profile.then_some(4)
}

/// `C:\Users\x\AppData` -> `<sandbox>\C\Users\x\AppData`.
pub(crate) fn sandbox_path(sandbox: &Path, target: &Path) -> PathBuf {
    let mut out = sandbox.to_path_buf();
    for c in target.components() {
        match c {
            Component::Prefix(p) => {
                let drive = p.as_os_str().to_string_lossy().replace(['\\', '?', ':'], " ");
                out.push(drive.trim().replace(' ', "_"));
            }
            Component::Normal(s) => out.push(s),
            _ => {}
        }
    }
    out
}

pub(crate) fn is_plain_blob_name(name: &str) -> bool {
    name.ends_with(".bin") && !name.contains(['/', '\\', ':']) && !name.starts_with('.')
}

/// Winget ids look like `Publisher.Package`; never let one be parsed as a CLI option.
pub(crate) fn is_valid_winget_id(id: &str) -> bool {
    id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id.chars().all(|c| c.is_ascii_alphanumeric() || "._-+".contains(c))
}

// ---- winget -----------------------------------------------------------------

pub(crate) fn hidden_command(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub(crate) fn classify_winget(code: Option<i32>, output: &str) -> (InstallStatus, String) {
    const ALREADY_INSTALLED: i32 = 0x8A15_0061_u32 as i32;
    const NO_APPLICABLE_UPGRADE: i32 = 0x8A15_002B_u32 as i32;
    const NO_PACKAGE_FOUND: i32 = 0x8A15_0014_u32 as i32;
    const REBOOT_REQUIRED: i32 = 0x8A15_0109_u32 as i32;

    let status = match code {
        Some(0) => InstallStatus::Installed,
        Some(ALREADY_INSTALLED | NO_APPLICABLE_UPGRADE) => InstallStatus::AlreadyInstalled,
        Some(REBOOT_REQUIRED) => InstallStatus::RebootRequired,
        Some(NO_PACKAGE_FOUND) => InstallStatus::NotFound,
        _ if output.to_lowercase().contains("already installed") => InstallStatus::AlreadyInstalled,
        _ => InstallStatus::Failed,
    };
    let last = last_meaningful_line(output);
    let detail = match (status, code) {
        (InstallStatus::Failed, Some(c)) => format!("exit code 0x{:08X}: {last}", c as u32),
        _ => last,
    };
    (status, detail)
}

/// winget redraws spinners/progress bars with `\r`; keep the last line with real text.
fn last_meaningful_line(output: &str) -> String {
    output
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|l| l.chars().any(|c| c.is_alphanumeric()))
        .last()
        .unwrap_or("")
        .chars()
        .take(300)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{self, MANIFEST_FILE, MANIFEST_VERSION, MANIFEST_VERSION_SPLIT, ManifestApp, ManifestCustomPath};
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("pfa-restore-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }

        fn file(&self, rel: &str, data: &[u8]) {
            let p = self.path(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct FakeInstaller {
        calls: RefCell<Vec<String>>,
        version: Option<String>,
    }

    impl FakeInstaller {
        fn working() -> Self {
            FakeInstaller { version: Some("v-test".into()), ..Default::default() }
        }
    }

    impl Installer for FakeInstaller {
        fn version(&self) -> Result<String, String> {
            self.version.clone().ok_or_else(|| "winget is not available".into())
        }
        fn install(&self, id: &str) -> (InstallStatus, String) {
            self.calls.borrow_mut().push(id.to_string());
            (InstallStatus::Installed, "Successfully installed".into())
        }
    }

    /// Relative path -> file bytes (`None` for directories).
    fn tree(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
        walkdir::WalkDir::new(root)
            .min_depth(1)
            .into_iter()
            .map(Result::unwrap)
            .map(|e| {
                let rel = e.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                (rel, e.file_type().is_file().then(|| fs::read(e.path()).unwrap()))
            })
            .collect()
    }

    struct Fixture {
        backup: PathBuf,
        profile_src: PathBuf,
        data_src: PathBuf,
        gitconfig: PathBuf,
    }

    const CODE_TEMPLATE: &str = r"%APPDATA%\PfaRestoreTest\Code\User";
    const CODE_EXT_TEMPLATE: &str = r"%USERPROFILE%\.pfa-restore-test-vscode";
    const GIT_TEMPLATE: &str = r"%USERPROFILE%\.pfa-restore-test-gitconfig";
    const OLD_DATASET: &str = r"C:\Users\OldUser\Desktop\dataset";

    /// A realistic backup: a multi-path app, a single-file profile, a reinstall-only app,
    /// an unmapped app and a custom folder recorded under a different (old) user profile.
    fn build_backup(s: &Scratch) -> Fixture {
        build_backup_with(s, compressor::PART_SIZE)
    }

    /// Same backup, but every blob is split into `part_size`-byte parts (manifest 1.1 when any split).
    fn build_backup_with(s: &Scratch, part_size: u64) -> Fixture {
        let noise: Vec<u8> = (0..1_500_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        s.file("src/profile/settings.json", b"{\"editor.fontSize\": 14}");
        s.file("src/profile/snippets/rust.json", b"{}");
        s.file("src/profile/globalStorage/state.vscdb", &noise[..200_000]);
        s.file("src/extensions/extensions.json", b"[]");
        s.file("src/dataset/a.csv", b"x,y\n1,2\n");
        s.file("src/dataset/images/1.png", &noise);
        fs::create_dir_all(s.path("src/dataset/empty")).unwrap();
        s.file("src/.gitconfig", b"[user]\n\tname = Test\n");

        let backup = s.path("backup");
        fs::create_dir_all(&backup).unwrap();
        let never = AtomicBool::new(false);
        let pack = |src: &str, blob: &str| {
            let st = compressor::write_blob(&s.path(src), &[], &backup.join(blob), part_size, &never, &mut |_, _| {}).unwrap();
            BlobSummary {
                original_size_bytes: st.original_bytes,
                compressed_size_bytes: st.compressed_bytes,
                file_count: st.file_count,
                // The fixture is a legacy (1.x) backup: no checksums recorded.
                blob_parts: st.parts.into_iter().map(|p| BlobPart { blake3: None, ..p }).collect(),
                blake3: None,
            }
        };
        let app = |id: Option<&str>, name: &str, path: Option<&str>, blob: Option<&str>, stats: BlobSummary| ManifestApp {
            id: id.map(Into::into),
            name: name.into(),
            version: None,
            config_path: path.map(Into::into),
            blob_file: blob.map(Into::into),
            excludes: vec![],
            stats,
            source: Default::default(),
        };
        let mut manifest = BackupManifest {
            manifest_version: MANIFEST_VERSION.into(),
            created_at: "2026-11-11T00:00:00Z".into(),
            os: "Windows".into(),
            user_profile: Some(r"C:\Users\OldUser".into()),
            apps: vec![
                app(Some("Microsoft.VisualStudioCode"), "VS Code", Some(CODE_TEMPLATE), Some("app_code.bin"), pack("src/profile", "app_code.bin")),
                app(Some("Microsoft.VisualStudioCode"), "VS Code", Some(CODE_EXT_TEMPLATE), Some("app_code_2.bin"), pack("src/extensions", "app_code_2.bin")),
                app(Some("Git.Git"), "Git", Some(GIT_TEMPLATE), Some("app_git.bin"), pack("src/.gitconfig", "app_git.bin")),
                app(Some("7zip.7zip"), "7-Zip", None, None, BlobSummary::default()),
                app(None, "Some Tool", None, None, BlobSummary::default()),
            ],
            custom_paths: vec![ManifestCustomPath {
                original_path: OLD_DATASET.into(),
                blob_file: "data_dataset.bin".into(),
                stats: pack("src/dataset", "data_dataset.bin"),
            }],
            skipped_files: vec![],
            ..Default::default()
        };
        manifest.manifest_version = manifest.required_version().into();
        manifest::write(&backup, &manifest).unwrap();
        Fixture {
            backup,
            profile_src: s.path("src/profile"),
            data_src: s.path("src/dataset"),
            gitconfig: s.path("src/.gitconfig"),
        }
    }

    fn request(f: &Fixture, sandbox: &Path, dry_run: bool) -> RestoreRequest {
        RestoreRequest {
            backup_dir: f.backup.to_string_lossy().into_owned(),
            install_apps: true,
            overwrite_existing: true,
            dry_run,
            sandbox_root: Some(sandbox.to_string_lossy().into_owned()),
        }
    }

    fn sandboxed(sandbox: &Path, template: &str) -> PathBuf {
        sandbox_path(sandbox, &resolve_template(template).unwrap())
    }

    fn restore(req: &RestoreRequest, installer: &FakeInstaller) -> Result<RestoreReport, String> {
        run_restore(req, installer, &AtomicBool::new(false), &mut |_| {})
    }

    #[test]
    fn mock_restore_into_sandbox_restores_everything_byte_for_byte() {
        let s = Scratch::new("full");
        let f = build_backup(&s);
        let sandbox = s.path("sandbox");
        let installer = FakeInstaller::working();

        let report = restore(&request(&f, &sandbox, false), &installer).unwrap();

        // Each winget id exactly once, in manifest order; the unmapped app is listed for manual install.
        assert_eq!(*installer.calls.borrow(), ["Microsoft.VisualStudioCode", "Git.Git", "7zip.7zip"]);
        assert_eq!(report.manual_apps, ["Some Tool"]);
        assert!(report.installs.iter().all(|i| i.status == InstallStatus::Installed));
        assert_eq!(report.installs[0].name, "VS Code");
        assert!(report.items.iter().all(|i| i.status == ItemStatus::Restored), "{:#?}", report.items);

        assert_eq!(tree(&sandboxed(&sandbox, CODE_TEMPLATE)), tree(&f.profile_src));
        assert_eq!(fs::read(sandboxed(&sandbox, GIT_TEMPLATE)).unwrap(), fs::read(&f.gitconfig).unwrap());

        // The custom folder moved from C:\Users\OldUser onto the current profile.
        let profile = std::env::var("USERPROFILE").unwrap();
        let dataset = sandbox_path(&sandbox, &Path::new(&profile).join(r"Desktop\dataset"));
        assert_eq!(tree(&dataset), tree(&f.data_src));
        assert!(dataset.join("empty").is_dir());

        // Nothing escaped the sandbox.
        assert!(!resolve_template(CODE_TEMPLATE).unwrap().exists());
        assert!(!resolve_template(GIT_TEMPLATE).unwrap().exists());
    }

    /// Scripted installer for the fallback chain: `(pm, id) -> result`, anything else is NotFound.
    #[derive(Default)]
    struct ChainInstaller {
        calls: RefCell<Vec<String>>,
        results: Vec<((Pm, &'static str), InstallStatus)>,
    }

    impl Installer for ChainInstaller {
        fn version(&self) -> Result<String, String> {
            Ok("v-test".into())
        }
        fn install(&self, id: &str) -> (InstallStatus, String) {
            self.install_batch(Pm::Winget, &[id.to_string()]).remove(0)
        }
        fn install_batch(&self, pm: Pm, ids: &[String]) -> Vec<(InstallStatus, String)> {
            ids.iter()
                .map(|id| {
                    self.calls.borrow_mut().push(format!("{pm:?} {id}"));
                    let status = self.results.iter().find(|((p, i), _)| *p == pm && *i == id).map_or(InstallStatus::NotFound, |(_, s)| *s);
                    (status, String::new())
                })
                .collect()
        }
        fn install_direct(&self, url: &str, args: Option<&str>) -> (InstallStatus, String) {
            self.calls.borrow_mut().push(format!("direct {url} {}", args.unwrap_or("")));
            (InstallStatus::Installed, String::new())
        }
    }

    #[test]
    fn install_sources_survive_the_manifest_on_disk_and_a_portable_folder_round_trips_through_zstd() {
        use crate::manifest::AppSource;
        use crate::pkgsource::InstallSource;
        let s = Scratch::new("sources");
        let noise: Vec<u8> = (0..900_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
        s.file("src/portable/tool.exe", &noise);
        s.file("src/portable/data/config.ini", b"[a]\nb=1\n");
        fs::create_dir_all(s.path("src/portable/empty")).unwrap();

        let backup = s.path("backup");
        fs::create_dir_all(&backup).unwrap();
        let st = compressor::write_blob(&s.path("src/portable"), &[], &backup.join("data_portable.bin"), compressor::PART_SIZE, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        let stats = BlobSummary { original_size_bytes: st.original_bytes, compressed_size_bytes: st.compressed_bytes, file_count: st.file_count, blob_parts: vec![], blake3: None };
        const OLD_PORTABLE: &str = r"C:\Users\OldUser\Tools\MyPortable";
        let app = |id: Option<&str>, name: &str, source: AppSource| ManifestApp {
            id: id.map(Into::into),
            name: name.into(),
            version: None,
            config_path: None,
            blob_file: None,
            excludes: vec![],
            stats: BlobSummary::default(),
            source,
        };
        let manifest_in = BackupManifest {
            manifest_version: MANIFEST_VERSION.into(),
            created_at: "2026-12-18T00:00:00Z".into(),
            os: "Windows".into(),
            user_profile: Some(r"C:\Users\OldUser".into()),
            apps: vec![
                app(None, "Scoop Only", AppSource { install_source: Some(InstallSource::Scoop), scoop_id: Some("extras/scooponly".into()), ..Default::default() }),
                app(Some("Gone.Winget"), "Gone", AppSource { install_source: Some(InstallSource::Winget), scoop_id: Some("gone".into()), choco_id: Some("gone-choco".into()), ..Default::default() }),
                app(None, "Direct Tool", AppSource { install_source: Some(InstallSource::Direct), direct_url: Some("https://dl.example.com/t.exe".into()), silent_args: Some("/S".into()), ..Default::default() }),
                app(None, "My Portable", AppSource { install_source: Some(InstallSource::Portable), portable_path: Some(OLD_PORTABLE.into()), ..Default::default() }),
                app(None, "Nowhere", AppSource { choco_id: Some("nowhere".into()), ..Default::default() }),
                app(None, "Plain Unknown", AppSource::default()),
            ],
            custom_paths: vec![ManifestCustomPath { original_path: OLD_PORTABLE.into(), blob_file: "data_portable.bin".into(), stats }],
            ..Default::default()
        };
        manifest::write(&backup, &manifest_in).unwrap();

        // The new fields are really in the file, and read back identically.
        let text = fs::read_to_string(backup.join(MANIFEST_FILE)).unwrap();
        for key in ["\"install_source\": \"portable\"", "\"scoop_id\"", "\"choco_id\"", "\"direct_url\"", "\"silent_args\"", "\"portable_path\""] {
            assert!(text.contains(key), "{key} missing in {text}");
        }
        let loaded = load_manifest(&backup).unwrap();
        for (a, b) in manifest_in.apps.iter().zip(&loaded.apps) {
            assert_eq!((&a.id, &a.name, &a.source), (&b.id, &b.name, &b.source));
        }
        assert_eq!(loaded.apps[3].source.portable_path.as_deref(), Some(OLD_PORTABLE));
        // An app without any of the fields writes none of them (older agents see no difference).
        assert!(!text.split("Plain Unknown").nth(1).unwrap().split('}').next().unwrap().contains("scoop_id"));

        // Restore into a sandbox with a scripted installer.
        let installer = ChainInstaller {
            results: vec![((Pm::Scoop, "extras/scooponly"), InstallStatus::Installed), ((Pm::Choco, "gone-choco"), InstallStatus::Installed)],
            ..Default::default()
        };
        let sandbox = s.path("sandbox");
        let req = RestoreRequest { backup_dir: backup.to_string_lossy().into_owned(), install_apps: true, overwrite_existing: true, dry_run: false, sandbox_root: Some(sandbox.to_string_lossy().into_owned()) };
        let report = run_restore(&req, &installer, &AtomicBool::new(false), &mut |_| {}).unwrap();

        // winget not found -> scoop not found -> chocolatey installs; the portable app runs no installer.
        assert_eq!(
            *installer.calls.borrow(),
            ["Scoop extras/scooponly", "Winget Gone.Winget", "Scoop gone", "Choco gone-choco", "direct https://dl.example.com/t.exe /S", "Choco nowhere"]
        );
        let status = |name: &str| report.installs.iter().find(|i| i.name == name).unwrap_or_else(|| panic!("{name}")).status;
        assert_eq!(status("Scoop Only"), InstallStatus::Installed);
        assert_eq!(status("Gone"), InstallStatus::Installed);
        assert_eq!(status("Direct Tool"), InstallStatus::Installed);
        assert_eq!(status("My Portable"), InstallStatus::Portable);
        assert_eq!(status("Nowhere"), InstallStatus::NotFound);
        assert!(report.installs.iter().find(|i| i.name == "Gone").unwrap().detail.contains("winget: not found; scoop: not found; chocolatey: installed"));
        // Nothing is lost: the failed and the unknown app are both on the manual list.
        assert_eq!(report.manual_apps, ["Plain Unknown", "Nowhere"]);

        // The portable folder came back from the zstd blob byte for byte, empty folder included.
        let profile = std::env::var("USERPROFILE").unwrap();
        let restored = sandbox_path(&sandbox, &Path::new(&profile).join(r"Tools\MyPortable"));
        assert_eq!(tree(&restored), tree(&s.path("src/portable")));
        assert!(restored.join("empty").is_dir());
    }

    #[test]
    fn dry_run_verifies_and_reports_but_changes_nothing() {
        let s = Scratch::new("dry");
        let f = build_backup(&s);
        let sandbox = s.path("sandbox");
        // One file already exists at a target: it must be counted, not touched.
        let existing = sandboxed(&sandbox, CODE_TEMPLATE).join("settings.json");
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        fs::write(&existing, b"local").unwrap();

        let installer = FakeInstaller::working();
        let plan = plan_restore(&request(&f, &sandbox, true), &installer, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert!(plan.problems.is_empty(), "{:?}", plan.problems);
        assert!(plan.items.iter().all(|i| i.verified));
        assert_eq!(plan.items[0].existing_files, 1);
        assert_eq!(plan.installs.len(), 3);
        assert_eq!(plan.winget_version.as_deref(), Some("v-test"));

        let report = restore(&request(&f, &sandbox, true), &installer).unwrap();
        assert!(report.dry_run);
        assert!(installer.calls.borrow().is_empty());
        assert!(report.items.iter().all(|i| i.status == ItemStatus::Planned));
        assert!(report.installs.iter().all(|i| i.status == InstallStatus::Planned));
        assert_eq!(tree(&sandbox).values().filter(|v| v.is_some()).count(), 1);
        assert_eq!(fs::read(&existing).unwrap(), b"local");
    }

    #[test]
    fn corrupted_blob_blocks_the_whole_restore() {
        let s = Scratch::new("corrupt");
        let f = build_backup(&s);
        let blob = f.backup.join("data_dataset.bin");
        let mut bytes = fs::read(&blob).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0x5A;
        fs::write(&blob, bytes).unwrap();

        let sandbox = s.path("sandbox");
        let installer = FakeInstaller::working();
        let err = restore(&request(&f, &sandbox, false), &installer).unwrap_err();
        assert!(err.contains("nothing was changed") && err.contains("dataset"), "{err}");
        assert!(installer.calls.borrow().is_empty(), "no app may be installed");
        assert!(!sandbox.exists(), "no file may be written");
    }

    #[test]
    fn missing_winget_blocks_unless_installs_are_off() {
        let s = Scratch::new("nowinget");
        let f = build_backup(&s);
        let sandbox = s.path("sandbox");
        let installer = FakeInstaller::default();
        assert!(restore(&request(&f, &sandbox, false), &installer).unwrap_err().contains("winget"));

        let mut req = request(&f, &sandbox, false);
        req.install_apps = false;
        let report = restore(&req, &installer).unwrap();
        assert!(report.installs.iter().all(|i| i.status == InstallStatus::Skipped));
        assert!(report.items.iter().all(|i| i.status == ItemStatus::Restored));
    }

    #[test]
    fn tampered_manifest_paths_are_rejected() {
        let s = Scratch::new("tamper");
        let f = build_backup(&s);
        let path = f.backup.join(MANIFEST_FILE);
        let mut m: BackupManifest = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        m.apps[0].config_path = Some(r"%APPDATA%\..\..\..\Windows\System32".into());
        m.apps[1].config_path = Some(r"%WINDIR%\System32".into());
        m.apps[2].blob_file = Some(r"..\..\evil.bin".into());
        m.apps[3].id = Some("--override".into());
        m.custom_paths[0].original_path = std::env::var("SystemRoot").unwrap() + r"\Temp\x";
        manifest::write(&f.backup, &m).unwrap();

        let plan = plan_restore(&request(&f, &s.path("sandbox"), false), &FakeInstaller::working(), &AtomicBool::new(false), &mut |_| {})
            .unwrap();
        assert_eq!(plan.problems.len(), 5, "{:#?}", plan.problems);
        assert!(plan.items.iter().all(|i| !i.verified));
    }

    #[test]
    fn template_resolution_is_restricted_to_user_profile_vars() {
        let appdata = std::env::var("APPDATA").unwrap();
        assert_eq!(resolve_template(r"%appdata%\Code\User").unwrap(), Path::new(&appdata).join(r"Code\User"));
        assert!(resolve_template(r"%USERPROFILE%\.gitconfig").is_ok());
        for bad in [r"%WINDIR%\x", r"%APPDATA%\..\x", r"%APPDATA%x", r"C:\x", r"%APPDATA%\%TEMP%", "%APPDATA"] {
            assert!(resolve_template(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn custom_paths_follow_the_user_profile() {
        let new = Path::new(r"C:\Users\New");
        let remap = |p: &str, old: Option<&str>| remap_profile(Path::new(p), old, Some(new));
        assert_eq!(remap(r"C:\Users\Old\Desktop\x", Some(r"C:\Users\Old")), Path::new(r"C:\Users\New\Desktop\x"));
        assert_eq!(remap(r"c:\users\old\Documents", Some(r"C:\Users\Old")), Path::new(r"C:\Users\New\Documents"));
        assert_eq!(remap(r"D:\datasets", Some(r"C:\Users\Old")), Path::new(r"D:\datasets"));
        // Legacy manifests without `user_profile`.
        assert_eq!(remap(r"C:\Users\Old\Pictures", None), Path::new(r"C:\Users\New\Pictures"));
        assert_eq!(remap(r"C:\Users\Public\Videos", None), Path::new(r"C:\Users\Public\Videos"));
    }

    #[test]
    fn sandbox_paths_keep_the_drive_as_a_folder() {
        assert_eq!(
            sandbox_path(Path::new(r"T:\sb"), Path::new(r"C:\Users\x\AppData")),
            Path::new(r"T:\sb\C\Users\x\AppData")
        );
    }

    fn read_manifest(f: &Fixture) -> BackupManifest {
        serde_json::from_slice(&fs::read(f.backup.join(MANIFEST_FILE)).unwrap()).unwrap()
    }

    #[test]
    fn ordinary_backups_stay_manifest_1_0_with_plain_bin_files() {
        let s = Scratch::new("plain");
        let f = build_backup(&s);
        assert_eq!(read_manifest(&f).manifest_version, MANIFEST_VERSION);
        assert!(!fs::read_to_string(f.backup.join(MANIFEST_FILE)).unwrap().contains("blob_parts"));
        assert!(f.backup.join("data_dataset.bin").is_file());
    }

    #[test]
    fn split_backup_restores_byte_for_byte_like_an_unsplit_one() {
        let s = Scratch::new("splitrestore");
        let f = build_backup_with(&s, 4096);

        // Manifest 1.1; the big blob exists only as ordered parts, tiny ones stay plain `.bin`.
        let m = read_manifest(&f);
        assert_eq!(m.manifest_version, MANIFEST_VERSION_SPLIT);
        let parts = &m.custom_paths[0].stats.blob_parts;
        assert!(parts.len() > 1, "{} parts", parts.len());
        assert!(!f.backup.join("data_dataset.bin").exists());
        assert!(parts.iter().all(|p| f.backup.join(&p.file).metadata().unwrap().len() == p.size_bytes && p.size_bytes <= 4096));
        assert!(m.apps[2].stats.blob_parts.is_empty() && f.backup.join("app_git.bin").is_file());

        let sandbox = s.path("sandbox");
        let installer = FakeInstaller::working();
        let plan = plan_restore(&request(&f, &sandbox, true), &installer, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert!(plan.problems.is_empty(), "{:?}", plan.problems);
        assert!(plan.items.iter().all(|i| i.verified));
        assert_eq!(plan.items.last().unwrap().parts.len(), parts.len());

        let report = restore(&request(&f, &sandbox, false), &installer).unwrap();
        assert!(report.items.iter().all(|i| i.status == ItemStatus::Restored), "{:#?}", report.items);

        assert_eq!(tree(&sandboxed(&sandbox, CODE_TEMPLATE)), tree(&f.profile_src));
        assert_eq!(fs::read(sandboxed(&sandbox, GIT_TEMPLATE)).unwrap(), fs::read(&f.gitconfig).unwrap());
        let profile = std::env::var("USERPROFILE").unwrap();
        let dataset = sandbox_path(&sandbox, &Path::new(&profile).join(r"Desktop\dataset"));
        assert_eq!(tree(&dataset), tree(&f.data_src));
    }

    #[test]
    fn a_missing_part_blocks_the_whole_restore_and_names_the_file() {
        let s = Scratch::new("missingpart");
        let f = build_backup_with(&s, 4096);
        fs::remove_file(f.backup.join("data_dataset.bin.part2")).unwrap();

        let sandbox = s.path("sandbox");
        let installer = FakeInstaller::working();
        let err = restore(&request(&f, &sandbox, false), &installer).unwrap_err();
        assert!(err.contains("nothing was changed") && err.contains("data_dataset.bin.part2") && err.contains("missing"), "{err}");
        assert!(installer.calls.borrow().is_empty(), "no app may be installed");
        assert!(!sandbox.exists(), "no file may be written");
    }

    #[test]
    fn a_truncated_part_is_reported_with_its_sizes() {
        let s = Scratch::new("truncpart");
        let f = build_backup_with(&s, 4096);
        let part = f.backup.join("data_dataset.bin.part1");
        let bytes = fs::read(&part).unwrap();
        fs::write(&part, &bytes[..bytes.len() - 100]).unwrap(); // a copy cut short, e.g. a pulled USB stick

        let err = restore(&request(&f, &s.path("sandbox"), false), &FakeInstaller::working()).unwrap_err();
        assert!(err.contains("data_dataset.bin.part1") && err.contains("incomplete"), "{err}");
        assert!(err.contains(&(bytes.len() - 100).to_string()) && err.contains(&bytes.len().to_string()), "{err}");
    }

    #[test]
    fn part_names_from_the_manifest_must_follow_the_pattern() {
        let s = Scratch::new("partnames");
        let f = build_backup_with(&s, 4096);
        let mut m = read_manifest(&f);
        let parts = &mut m.custom_paths[0].stats.blob_parts;
        parts[0].file = r"..\..\evil.bin".into();
        parts.swap(1, 2); // out-of-order parts are rejected too
        manifest::write(&f.backup, &m).unwrap();

        let plan = plan_restore(&request(&f, &s.path("sandbox"), false), &FakeInstaller::working(), &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert!(plan.problems.iter().any(|p| p.contains("unexpected blob part")), "{:?}", plan.problems);
        assert!(plan.items.iter().all(|i| i.label == OLD_DATASET || i.verified));
        assert!(!plan.items.last().unwrap().verified);
    }

    #[test]
    fn unknown_manifest_versions_are_refused_clearly() {
        let s = Scratch::new("version");
        let f = build_backup(&s);
        let mut m = read_manifest(&f);
        m.manifest_version = "9.9".into();
        manifest::write(&f.backup, &m).unwrap();

        let err = restore(&request(&f, &s.path("sandbox"), false), &FakeInstaller::working()).unwrap_err();
        assert!(err.contains("unsupported manifest version 9.9") && err.contains("1.0, 1.1"), "{err}");
    }

    #[test]
    fn winget_exit_codes_are_classified() {
        assert_eq!(classify_winget(Some(0), "Successfully installed").0, InstallStatus::Installed);
        assert_eq!(classify_winget(Some(0x8A15_0061_u32 as i32), "").0, InstallStatus::AlreadyInstalled);
        assert_eq!(classify_winget(Some(0x8A15_002B_u32 as i32), "").0, InstallStatus::AlreadyInstalled);
        assert_eq!(classify_winget(Some(0x8A15_0014_u32 as i32), "").0, InstallStatus::NotFound);
        assert_eq!(classify_winget(Some(0x8A15_0109_u32 as i32), "").0, InstallStatus::RebootRequired);
        let (status, detail) = classify_winget(Some(1), "  -\r  \\\r  Installer failed with exit code: 1603\r\n");
        assert_eq!(status, InstallStatus::Failed);
        assert_eq!(detail, "exit code 0x00000001: Installer failed with exit code: 1603");
        assert!(!is_valid_winget_id("--override"));
        assert!(is_valid_winget_id("Notepad++.Notepad++"));
    }

    #[test]
    fn launch_path_resolves_manifest_backup_dir_or_newest_backup() {
        let s = Scratch::new("launch");
        s.file(&format!("PostFormatBackup/20260101-000000/{MANIFEST_FILE}"), b"{}");
        s.file(&format!("PostFormatBackup/20261111-120000/{MANIFEST_FILE}"), b"{}");
        let root = s.path("PostFormatBackup");
        let newest = root.join("20261111-120000");
        assert_eq!(resolve_backup_path(&root), Some(newest.clone()));
        assert_eq!(resolve_backup_path(&newest), Some(newest.clone()));
        assert_eq!(resolve_backup_path(&newest.join(MANIFEST_FILE)), Some(newest));
        assert_eq!(resolve_backup_path(&s.path("nothing-here")), None);
    }

    /// Records blake3 sums of the files on disk in the fixture's manifest (legacy layout, any version).
    fn add_hashes(f: &Fixture) {
        let mut m = read_manifest(f);
        let never = AtomicBool::new(false);
        let hash = |name: &str| integrity::hash_file(&f.backup.join(name), &never).unwrap();
        let stats = m.apps.iter_mut().map(|a| (a.blob_file.clone(), &mut a.stats)).chain(
            m.custom_paths.iter_mut().map(|c| (Some(c.blob_file.clone()), &mut c.stats)),
        );
        for (blob, stats) in stats {
            let Some(blob) = blob else { continue };
            if stats.blob_parts.is_empty() {
                stats.blake3 = Some(hash(&blob));
            }
            for part in &mut stats.blob_parts {
                part.blake3 = Some(hash(&part.file));
            }
        }
        manifest::write(&f.backup, &m).unwrap();
    }

    /// Turns the fixture into a `\PRE_RECOVERY\`-style bundle: blobs in `blobs\`, `manifest.json`, version 2.0.
    fn into_bundle(f: &Fixture) {
        add_hashes(f);
        let mut m = read_manifest(f);
        fs::create_dir(f.backup.join("blobs")).unwrap();
        for entry in fs::read_dir(&f.backup).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("app_") || name.starts_with("data_") {
                fs::rename(entry.path(), f.backup.join("blobs").join(&name)).unwrap();
            }
        }
        fs::remove_file(f.backup.join(MANIFEST_FILE)).unwrap();
        m.manifest_version = MANIFEST_VERSION_BUNDLE.into();
        manifest::write(&f.backup, &m).unwrap();
        assert!(f.backup.join("manifest.json").is_file());
    }

    #[test]
    fn a_corrupted_chunk_is_named_by_its_blake3_before_any_decoding() {
        let s = Scratch::new("hashmismatch");
        let f = build_backup_with(&s, 4096);
        add_hashes(&f);
        let installer = FakeInstaller::working();
        let sandbox = s.path("sandbox");
        let ok = plan_restore(&request(&f, &sandbox, true), &installer, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert!(ok.problems.is_empty(), "{:?}", ok.problems);

        let part = f.backup.join("data_dataset.bin.part2");
        let mut bytes = fs::read(&part).unwrap();
        bytes[10] ^= 0x01; // same length, one flipped bit
        fs::write(&part, bytes).unwrap();

        let err = restore(&request(&f, &sandbox, false), &installer).unwrap_err();
        assert!(err.contains("data_dataset.bin.part2: blake3 mismatch"), "{err}");
        assert!(!err.contains("failed verification"), "must be caught by the checksum, not the decoder: {err}");
        assert!(installer.calls.borrow().is_empty() && !sandbox.exists());
    }

    #[test]
    fn bundle_layout_restores_and_is_detected_by_its_manifest() {
        let s = Scratch::new("bundle");
        let f = build_backup_with(&s, 4096);
        into_bundle(&f);

        assert_eq!(resolve_backup_path(&f.backup), Some(f.backup.clone()));
        assert_eq!(resolve_backup_path(&f.backup.join("manifest.json")), Some(f.backup.clone()));
        let sandbox = s.path("sandbox");
        let installer = FakeInstaller::working();
        let report = restore(&request(&f, &sandbox, false), &installer).unwrap();
        assert!(report.items.iter().all(|i| i.status == ItemStatus::Restored), "{:#?}", report.items);
        assert_eq!(tree(&sandboxed(&sandbox, CODE_TEMPLATE)), tree(&f.profile_src));
    }

    #[test]
    fn a_bundle_manifest_without_checksums_is_refused_but_legacy_ones_are_not() {
        let s = Scratch::new("nohash");
        let f = build_backup(&s);
        let mut m = read_manifest(&f);
        m.manifest_version = MANIFEST_VERSION_BUNDLE.into(); // claims 2.0, records no checksums
        manifest::write(&f.backup, &m).unwrap();
        fs::remove_file(f.backup.join(MANIFEST_FILE)).unwrap(); // write() above created manifest.json
        fs::create_dir(f.backup.join("blobs")).unwrap();
        for e in fs::read_dir(&f.backup).unwrap().flatten() {
            if e.file_name().to_string_lossy().ends_with(".bin") {
                fs::rename(e.path(), f.backup.join("blobs").join(e.file_name())).unwrap();
            }
        }
        let err = restore(&request(&f, &s.path("sandbox"), false), &FakeInstaller::working()).unwrap_err();
        assert!(err.contains("records no checksum"), "{err}");
    }

    /// Real backup to a drive, then a full restore of it into a temp sandbox (no winget calls):
    /// `PFA_E2E_TARGET=D:\ cargo test host_backup_restore_e2e -- --ignored --nocapture`
    #[test]
    #[ignore = "writes a backup to the drive in PFA_E2E_TARGET"]
    fn host_backup_restore_e2e() {
        use crate::analyzer;
        use crate::backup;
        use crate::models::{AppSelection, BackupRequest};
        use crate::scanner::appdata_map;

        let target = std::env::var("PFA_E2E_TARGET").expect("set PFA_E2E_TARGET, e.g. D:\\");
        let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("docs").canonicalize().unwrap();
        let docs = PathBuf::from(docs.to_string_lossy().trim_start_matches(r"\\?\"));
        // Apps that are usually closed, so their files don't change between backup and comparison.
        let apps = ["Git", "OBS Studio"];
        let req = BackupRequest {
            target_root: target,
            apps: apps.map(|name| AppSelection { name: name.into(), ..Default::default() }).into(),
            custom_paths: vec![docs.to_string_lossy().into_owned()],
            ..Default::default()
        };
        // `PFA_E2E_PART_SIZE=16384` forces multi-part blobs on a real drive.
        let part_size = std::env::var("PFA_E2E_PART_SIZE").ok().and_then(|v| v.parse().ok()).unwrap_or(compressor::PART_SIZE);
        let meta = backup::BundleMeta { agent_exe: None, ..Default::default() };
        let result =
            backup::run_backup_with_part_size(&req, part_size, &meta, &AtomicBool::new(false), &mut |_| {}).unwrap();
        println!("backup: {} blobs, {} files, {} -> {} bytes, {} skipped",
            result.blob_count, result.file_count, result.original_bytes, result.compressed_bytes, result.skipped_files.len());
        let written = load_manifest(Path::new(&result.backup_dir)).unwrap();
        let part_counts: Vec<usize> = written.apps.iter().map(|a| &a.stats).chain(written.custom_paths.iter().map(|c| &c.stats)).map(|s| s.blob_parts.len()).collect();
        println!("manifest {} part counts per blob {:?}; files on disk: {:?}", written.manifest_version, part_counts,
            fs::read_dir(&result.backup_dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect::<Vec<_>>());

        let detected = detect_backups();
        assert!(detected.backups.iter().any(|b| b.backup_dir.eq_ignore_ascii_case(&result.backup_dir)));

        let s = Scratch::new("host");
        let sandbox = s.path("sandbox");
        let installer = FakeInstaller::working();
        let rreq = RestoreRequest {
            backup_dir: result.backup_dir.clone(),
            install_apps: true,
            overwrite_existing: true,
            dry_run: false,
            sandbox_root: Some(sandbox.to_string_lossy().into_owned()),
        };
        let mut events = 0;
        let report = run_restore(&rreq, &installer, &AtomicBool::new(false), &mut |_| events += 1).unwrap();
        println!("restore: installs {:?}, {} progress events", installer.calls.borrow(), events);
        for item in &report.items {
            println!("  {:?} {} -> {} ({} files)", item.status, item.label, item.target_path, item.files_written);
        }
        assert!(report.items.iter().all(|i| i.status == ItemStatus::Restored));
        let ids = installer.calls.borrow().clone();
        assert_eq!(ids.len(), ids.iter().collect::<HashSet<_>>().len(), "duplicate installs");

        // Compare every restored location with the live source (after the same exclusions).
        // Files skipped as locked during backup are excluded from the comparison.
        let skipped: HashSet<String> = result.skipped_files.iter().map(|f| f.path.to_lowercase()).collect();
        let source_tree = |root: &Path, excludes: &[String]| -> BTreeMap<String, Option<Vec<u8>>> {
            if root.is_file() {
                return BTreeMap::from([(String::new(), Some(fs::read(root).unwrap()))]);
            }
            analyzer::walk(root, excludes)
                .map(Result::unwrap)
                .filter(|e| e.file_type().is_dir() || e.file_type().is_file())
                .filter(|e| !skipped.contains(&e.path().to_string_lossy().to_lowercase()))
                .map(|e| {
                    let rel = e.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                    (rel, e.file_type().is_file().then(|| fs::read(e.path()).unwrap()))
                })
                .collect()
        };
        let restored_tree = |p: &Path| {
            if p.is_file() { BTreeMap::from([(String::new(), Some(fs::read(p).unwrap()))]) } else { tree(p) }
        };
        let mut compared = 0;
        for name in apps {
            let rule = appdata_map::find_rule(name).unwrap();
            for path_rule in rule.paths {
                let src = path_rule.resolve().unwrap();
                let excludes: Vec<String> = path_rule.excludes.iter().map(|s| s.to_string()).collect();
                let restored = sandbox_path(&sandbox, &src);
                let mut got = restored_tree(&restored);
                got.retain(|k, _| !skipped.contains(&src.join(k).to_string_lossy().to_lowercase()));
                assert_eq!(got, source_tree(&src, &excludes), "{}", src.display());
                println!("  identical: {}", src.display());
                compared += 1;
            }
        }
        assert_eq!(restored_tree(&sandbox_path(&sandbox, &docs)), source_tree(&docs, &[]));
        println!("  identical: {}", docs.display());
        assert_eq!(compared + 1, report.items.len());

        fs::remove_dir_all(&result.backup_dir).unwrap();
        let _ = fs::remove_dir(Path::new(&result.backup_dir).parent().unwrap());
    }

    /// Verifies (fully decodes, writes nothing) an existing backup, e.g. one made by an older agent:
    /// `PFA_VERIFY_DIR=D:\PostFormatBackup\20261111-154522 cargo test host_verify_backup -- --ignored --nocapture`
    #[test]
    #[ignore = "reads the backup in PFA_VERIFY_DIR"]
    fn host_verify_backup() {
        let dir = std::env::var("PFA_VERIFY_DIR").expect("set PFA_VERIFY_DIR to a backup folder");
        let req = RestoreRequest {
            backup_dir: dir,
            install_apps: false,
            overwrite_existing: true,
            dry_run: true,
            sandbox_root: Some(std::env::temp_dir().join("pfa-verify-only").to_string_lossy().into_owned()),
        };
        let manifest = load_manifest(&resolve_backup_path(Path::new(&req.backup_dir)).unwrap()).unwrap();
        let plan = plan_restore(&req, &FakeInstaller::working(), &AtomicBool::new(false), &mut |_| {}).unwrap();
        println!("manifest {}; {} blobs verified: {:?}", manifest.manifest_version, plan.items.len(), plan.items.iter().map(|i| i.verified).collect::<Vec<_>>());
        assert!(plan.problems.is_empty(), "{:?}", plan.problems);
        assert!(plan.items.iter().all(|i| i.verified));
    }

    /// `cargo test host_winget_version -- --ignored --nocapture` (read-only).
    #[test]
    #[ignore = "runs winget on the host"]
    fn host_winget_version() {
        println!("winget {}", Winget.version().unwrap());
    }
}
