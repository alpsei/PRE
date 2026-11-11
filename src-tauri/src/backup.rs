//! Backup orchestration: turns a UI selection into a validated plan, then packages it (ADL-0006).

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime};

use crate::manifest::{self, BackupManifest, BlobSummary, ManifestApp, ManifestCustomPath, MANIFEST_VERSION};
use crate::models::{
    BackupPhase, BackupPlan, BackupProgress, BackupRequest, BackupResult, PlannedApp, PlannedSource, SourceKind,
};
use crate::scanner::appdata_map;
use crate::{analyzer, compressor, storage};

pub const BACKUP_DIR_NAME: &str = "PostFormatBackup";
/// Standalone copy of the agent placed in `<drive>\PostFormatBackup\`.
pub const AGENT_EXE_NAME: &str = "PostFormatAgent.exe";
/// Headroom on top of the uncompressed source size (manifest, filesystem overhead).
const FREE_SPACE_MARGIN: u64 = 256 * 1024 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// Resolves and measures everything selected and lists anything that blocks the backup.
/// Space is checked against the uncompressed size, so the estimate is conservative.
pub fn build_plan(req: &BackupRequest) -> BackupPlan {
    let backup_root = PathBuf::from(&req.target_root).join(BACKUP_DIR_NAME);
    let mut problems = Vec::new();
    let mut notes = Vec::new();
    let mut sources = Vec::new();
    let mut reinstall_only = Vec::new();

    for app in &req.apps {
        let rule = appdata_map::find_rule(&app.name);
        let winget_id = rule.map(|r| r.winget_id.to_string());
        let mut has_source = false;
        for path_rule in rule.map_or(&[][..], |r| r.paths) {
            let Some(path) = path_rule.resolve().filter(|p| p.exists()) else {
                notes.push(format!("{}: {} not found, skipped", app.name, path_rule.template()));
                continue;
            };
            has_source = true;
            sources.push(PlannedSource {
                kind: SourceKind::App,
                label: app.name.clone(),
                app_name: Some(app.name.clone()),
                app_version: app.version.clone(),
                winget_id: winget_id.clone(),
                config_path: Some(path_rule.template()),
                path: path.to_string_lossy().into_owned(),
                excludes: path_rule.excludes.iter().map(|s| s.to_string()).collect(),
                size_bytes: 0,
                file_count: 0,
            });
        }
        if !has_source {
            reinstall_only.push(PlannedApp { name: app.name.clone(), version: app.version.clone(), winget_id });
        }
    }

    for raw in &req.custom_paths {
        let path = Path::new(raw);
        if !path.exists() {
            problems.push(format!("Selected folder not found: {raw}"));
            continue;
        }
        sources.push(PlannedSource {
            kind: SourceKind::Custom,
            label: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| raw.trim_end_matches(['\\', ':']).to_string()),
            app_name: None,
            app_version: None,
            winget_id: None,
            config_path: None,
            path: raw.clone(),
            excludes: Vec::new(),
            size_bytes: 0,
            file_count: 0,
        });
    }

    drop_nested_sources(&mut sources, &mut reinstall_only, &mut notes);

    for source in &mut sources {
        if is_within(&backup_root, Path::new(&source.path)) {
            // Blocking either way, so don't spend time measuring (it may be a whole drive).
            problems.push(format!(
                "{} contains the backup destination {}; pick another drive or a narrower folder",
                source.path,
                backup_root.display()
            ));
            continue;
        }
        match analyzer::analyze_directory(&source.path, &source.excludes) {
            Ok(node) => {
                source.size_bytes = node.size_bytes;
                source.file_count = node.file_count;
            }
            Err(err) => problems.push(err),
        }
    }
    let required_bytes = sources.iter().map(|s| s.size_bytes).sum::<u64>() + FREE_SPACE_MARGIN;

    let drive = storage::list_drives()
        .into_iter()
        .find(|d| d.root.eq_ignore_ascii_case(&req.target_root));
    let free_bytes = drive.as_ref().map_or(0, |d| d.free_bytes);
    match &drive {
        None => problems.push(format!("Destination drive {} is not available", req.target_root)),
        Some(d) if !d.ready => problems.push(format!(
            "Destination drive {} is not usable right now: {}",
            d.root,
            d.note.as_deref().unwrap_or("it did not respond")
        )),
        Some(d) if d.is_system => problems.push(format!(
            "{} is the Windows system drive; it is erased when Windows is reinstalled",
            d.root
        )),
        Some(d) if free_bytes < required_bytes => problems.push(format!(
            "Not enough free space on {}: {} needed, {} free",
            d.root,
            gib(required_bytes),
            gib(free_bytes)
        )),
        Some(d) => {
            // Only a drive that passed every check above is worth a test write. Any file system
            // is accepted; FAT-family volumes just get split blobs (no reformat needed).
            if let Err(problem) = storage::check_writable(Path::new(&d.root)) {
                problems.push(problem);
            }
            if storage::is_fat_family(d.filesystem.as_deref()) {
                notes.push(format!(
                    "{} is formatted as {}, which cannot hold files over 4 GB. Large backups are split into 2 GB parts (.part1, .part2, ...) automatically; no reformat is needed.",
                    d.root,
                    d.filesystem.as_deref().unwrap_or("FAT")
                ));
            }
        }
    }
    if sources.is_empty() && reinstall_only.is_empty() {
        problems.push("Nothing is selected for backup".into());
    }

    BackupPlan {
        target_root: req.target_root.clone(),
        backup_root: backup_root.to_string_lossy().into_owned(),
        sources,
        reinstall_only,
        required_bytes,
        free_bytes,
        problems,
        notes,
    }
}

/// Re-validates `req`, then writes blobs and `backup_manifest.json` into a new timestamped folder.
/// On failure or cancellation, only the folder created by this run is removed.
pub fn run_backup(
    req: &BackupRequest,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(BackupProgress),
) -> Result<BackupResult, String> {
    run_backup_with_part_size(req, compressor::PART_SIZE, cancel, emit)
}

/// [`run_backup`] with an explicit split size, so tests can exercise multi-part blobs cheaply.
pub fn run_backup_with_part_size(
    req: &BackupRequest,
    part_size: u64,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(BackupProgress),
) -> Result<BackupResult, String> {
    let plan = build_plan(req);
    if !plan.problems.is_empty() {
        return Err(plan.problems.join("\n"));
    }
    let (created_at, stamp) = manifest::timestamps(SystemTime::now());
    let backup_root = PathBuf::from(&plan.backup_root);
    fs::create_dir_all(&backup_root).map_err(|e| format!("cannot create {}: {e}", backup_root.display()))?;
    let dir = backup_root.join(stamp);
    fs::create_dir(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;

    let result = package(&plan, &dir, created_at, part_size, cancel, emit);
    if result.is_err() {
        let _ = fs::remove_dir_all(&dir);
    }
    result
}

fn package(
    plan: &BackupPlan,
    dir: &Path,
    created_at: String,
    part_size: u64,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(BackupProgress),
) -> Result<BackupResult, String> {
    let mut progress = BackupProgress {
        phase: BackupPhase::Compressing,
        source_index: 0,
        source_count: plan.sources.len(),
        source_label: String::new(),
        bytes_done: 0,
        bytes_total: plan.sources.iter().map(|s| s.size_bytes).sum(),
        files_done: 0,
    };
    let mut blob_names = HashSet::new();
    let mut apps = Vec::new();
    let mut custom_paths = Vec::new();
    let mut skipped_files = Vec::new();
    let (mut original_bytes, mut compressed_bytes, mut file_count) = (0, 0, 0);

    for (i, source) in plan.sources.iter().enumerate() {
        progress.source_index = i;
        progress.source_label = source.label.clone();
        emit(progress.clone());

        let prefix = match source.kind {
            SourceKind::App => "app",
            SourceKind::Custom => "data",
        };
        let blob_file = blob_name(prefix, &source.label, &mut blob_names);
        let mut last_emit = Instant::now();
        let stats = compressor::write_blob(
            Path::new(&source.path),
            &source.excludes,
            &dir.join(&blob_file),
            part_size,
            cancel,
            &mut |bytes, files| {
                progress.bytes_done += bytes;
                progress.files_done += files;
                if last_emit.elapsed() >= PROGRESS_INTERVAL {
                    last_emit = Instant::now();
                    emit(progress.clone());
                }
            },
        )
        .map_err(|e| match e.kind() {
            io::ErrorKind::Interrupted => compressor::CANCELLED.to_string(),
            _ => format!("{}: {e}", source.path),
        })?;

        original_bytes += stats.original_bytes;
        compressed_bytes += stats.compressed_bytes;
        file_count += stats.file_count;
        skipped_files.extend(stats.skipped);
        let summary = BlobSummary {
            original_size_bytes: stats.original_bytes,
            compressed_size_bytes: stats.compressed_bytes,
            file_count: stats.file_count,
            blob_parts: stats.parts,
        };
        match source.kind {
            SourceKind::App => apps.push(ManifestApp {
                id: source.winget_id.clone(),
                name: source.app_name.clone().unwrap_or_default(),
                version: source.app_version.clone(),
                config_path: source.config_path.clone(),
                blob_file: Some(blob_file),
                excludes: source.excludes.clone(),
                stats: summary,
            }),
            SourceKind::Custom => custom_paths.push(ManifestCustomPath {
                original_path: source.path.clone(),
                blob_file,
                stats: summary,
            }),
        }
    }
    apps.extend(plan.reinstall_only.iter().map(|app| ManifestApp {
        id: app.winget_id.clone(),
        name: app.name.clone(),
        version: app.version.clone(),
        config_path: None,
        blob_file: None,
        excludes: Vec::new(),
        stats: BlobSummary::default(),
    }));

    progress.phase = BackupPhase::Finalizing;
    emit(progress.clone());
    let mut manifest = BackupManifest {
        manifest_version: MANIFEST_VERSION.into(),
        created_at,
        os: "Windows".into(),
        user_profile: std::env::var("USERPROFILE").ok(),
        apps,
        custom_paths,
        skipped_files: skipped_files.clone(),
    };
    // 1.1 only when some blob is split, so ordinary backups stay readable by 1.0 agents.
    manifest.manifest_version = manifest.required_version().into();
    let manifest_path = manifest::write(dir, &manifest).map_err(|e| format!("cannot write manifest: {e}"))?;

    Ok(BackupResult {
        backup_dir: dir.to_string_lossy().into_owned(),
        manifest_path: manifest_path.to_string_lossy().into_owned(),
        blob_count: blob_names.len(),
        file_count,
        original_bytes,
        compressed_bytes,
        skipped_files,
        agent_path: None,
    })
}

/// Copies the running agent next to the backups so it can be launched after the format.
/// Best effort: a failed copy never fails the backup.
pub fn copy_agent(backup_dir: &Path) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let dest = backup_dir.parent()?.join(AGENT_EXE_NAME);
    fs::copy(&exe, &dest).ok()?;
    Some(dest.to_string_lossy().into_owned())
}

/// Drops sources that are already inside another selected source (first one wins for duplicates).
/// Apps left with no source of their own are still reinstalled, so they move to `reinstall_only`.
fn drop_nested_sources(sources: &mut Vec<PlannedSource>, reinstall_only: &mut Vec<PlannedApp>, notes: &mut Vec<String>) {
    let paths: Vec<PathBuf> = sources.iter().map(|s| PathBuf::from(&s.path)).collect();
    let covered = |i: usize| {
        (0..paths.len()).any(|j| j != i && is_within(&paths[i], &paths[j]) && (j < i || !is_within(&paths[j], &paths[i])))
    };
    let (dropped, kept): (Vec<_>, Vec<_>) = sources.drain(..).enumerate().partition(|(i, _)| covered(*i));
    *sources = kept.into_iter().map(|(_, s)| s).collect();

    for (_, s) in dropped {
        notes.push(format!("{} is already included in another selected location", s.path));
        if s.kind != SourceKind::App {
            continue;
        }
        let same_app = |name: &Option<String>, version: &Option<String>| *name == s.app_name && *version == s.app_version;
        let still_packaged = sources.iter().any(|k| same_app(&k.app_name, &k.app_version));
        let listed = reinstall_only.iter().any(|r| same_app(&Some(r.name.clone()), &r.version));
        if !still_packaged && !listed {
            reinstall_only.push(PlannedApp {
                name: s.app_name.clone().unwrap_or_default(),
                version: s.app_version.clone(),
                winget_id: s.winget_id.clone(),
            });
        }
    }
}

/// Case-insensitive, component-wise "`path` is `base` or below it".
pub(crate) fn is_within(path: &Path, base: &Path) -> bool {
    let parts = |p: &Path| -> Vec<String> {
        p.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect()
    };
    let (path, base) = (parts(path), parts(base));
    path.len() >= base.len() && path[..base.len()] == base[..]
}

/// `prefix_slug.bin`, unique within this backup.
fn blob_name(prefix: &str, label: &str, used: &mut HashSet<String>) -> String {
    let mut slug = String::new();
    for c in label.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('_') {
            slug.push('_');
        }
    }
    let mut slug = slug.trim_matches('_').chars().take(40).collect::<String>();
    if slug.is_empty() {
        slug = "item".into();
    }
    let mut name = format!("{prefix}_{slug}.bin");
    let mut n = 2;
    while !used.insert(name.clone()) {
        name = format!("{prefix}_{slug}_{n}.bin");
        n += 1;
    }
    name
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(kind: SourceKind, path: &str, app: Option<&str>) -> PlannedSource {
        PlannedSource {
            kind,
            label: app.unwrap_or("x").into(),
            app_name: app.map(Into::into),
            app_version: None,
            winget_id: None,
            config_path: None,
            path: path.into(),
            excludes: Vec::new(),
            size_bytes: 0,
            file_count: 0,
        }
    }

    #[test]
    fn is_within_is_case_insensitive_and_component_wise() {
        assert!(is_within(Path::new(r"D:\PostFormatBackup"), Path::new(r"d:\")));
        assert!(is_within(Path::new(r"C:\Users\A\Documents\x"), Path::new(r"c:\users\a\documents")));
        assert!(!is_within(Path::new(r"C:\Users\A\Documents2"), Path::new(r"C:\Users\A\Documents")));
        assert!(!is_within(Path::new(r"C:\Users"), Path::new(r"C:\Users\A")));
    }

    #[test]
    fn nested_and_duplicate_sources_are_dropped() {
        let mut sources = vec![
            source(SourceKind::App, r"C:\U\AppData\Roaming\JetBrains", Some("IntelliJ")),
            source(SourceKind::App, r"C:\U\AppData\Roaming\JetBrains", Some("PyCharm")),
            source(SourceKind::Custom, r"C:\U\Documents", None),
            source(SourceKind::Custom, r"C:\U\Documents\datasets", None),
        ];
        let mut reinstall = Vec::new();
        let mut notes = Vec::new();
        drop_nested_sources(&mut sources, &mut reinstall, &mut notes);

        let kept: Vec<_> = sources.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(kept, [r"C:\U\AppData\Roaming\JetBrains", r"C:\U\Documents"]);
        assert_eq!(sources[0].app_name.as_deref(), Some("IntelliJ"));
        // PyCharm's profile is packaged by IntelliJ's blob, but PyCharm itself must still be reinstalled.
        assert_eq!(reinstall.len(), 1);
        assert_eq!(reinstall[0].name, "PyCharm");
        assert_eq!(notes.len(), 2);
    }

    #[test]
    fn blob_names_are_slugged_and_unique() {
        let mut used = HashSet::new();
        assert_eq!(blob_name("app", "Microsoft Visual Studio Code (User)", &mut used), "app_microsoft_visual_studio_code_user.bin");
        assert_eq!(blob_name("data", "Documents", &mut used), "data_documents.bin");
        assert_eq!(blob_name("data", "documents", &mut used), "data_documents_2.bin");
        assert_eq!(blob_name("data", "Фото", &mut used), "data_item.bin");
    }

    #[test]
    fn plan_rejects_unknown_drive_and_empty_selection() {
        let plan = build_plan(&BackupRequest { target_root: "?:\\".into(), apps: vec![], custom_paths: vec![] });
        assert!(plan.problems.iter().any(|p| p.contains("not available")));
        assert!(plan.problems.iter().any(|p| p.contains("Nothing is selected")));
    }

    /// Full pipeline against a real drive, then cleans up after itself:
    /// `PFA_E2E_TARGET=D:\ cargo test host_backup_e2e -- --ignored --nocapture`
    #[test]
    #[ignore = "writes a backup to the drive in PFA_E2E_TARGET"]
    fn host_backup_e2e() {
        use crate::models::AppSelection;

        let target = std::env::var("PFA_E2E_TARGET").expect("set PFA_E2E_TARGET, e.g. D:\\");
        let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("docs").canonicalize().unwrap();
        let docs = docs.to_string_lossy().trim_start_matches(r"\\?\").to_string();
        let req = BackupRequest {
            target_root: target,
            apps: ["Git", "OBS Studio", "Unmapped Example App"]
                .map(|name| AppSelection { name: name.into(), version: None })
                .into(),
            custom_paths: vec![docs.clone()],
        };

        let plan = build_plan(&req);
        println!("plan: {} sources, {} reinstall-only, need {} / free {}, problems {:?}",
            plan.sources.len(), plan.reinstall_only.len(), plan.required_bytes, plan.free_bytes, plan.problems);
        assert!(plan.problems.is_empty());

        let mut events = 0;
        let result = run_backup(&req, &AtomicBool::new(false), &mut |_| events += 1).unwrap();
        println!("{result:#?}\nprogress events: {events}");
        let dir = PathBuf::from(&result.backup_dir);

        let manifest: BackupManifest =
            serde_json::from_slice(&fs::read(&result.manifest_path).unwrap()).unwrap();
        println!("{}", fs::read_to_string(&result.manifest_path).unwrap());
        assert_eq!(manifest.custom_paths.len(), 1);
        assert!(manifest.apps.iter().any(|a| a.name == "Unmapped Example App" && a.id.is_none() && a.blob_file.is_none()));

        // Every blob must extract to exactly what the plan measured.
        let scratch = std::env::temp_dir().join(format!("pfa-e2e-{}", std::process::id()));
        for (blob, source) in manifest
            .apps
            .iter()
            .filter_map(|a| a.blob_file.as_ref().map(|b| (b, a.stats.clone())))
            .chain(manifest.custom_paths.iter().map(|c| (&c.blob_file, c.stats.clone())))
        {
            let out = scratch.join(blob);
            let parts = compressor::part_paths(&dir, blob, &source.blob_parts);
            let files = compressor::extract_blob(&parts, &out, true, &AtomicBool::new(false), &mut |_| {})
                .unwrap()
                .files;
            let restored = analyzer::analyze_directory(&out.to_string_lossy(), &[]).unwrap();
            println!("{blob}: {files} files, {} bytes restored", restored.size_bytes);
            assert_eq!(files, source.file_count);
            assert_eq!(restored.size_bytes, source.original_size_bytes);
        }
        let git_blob = manifest.apps.iter().find(|a| a.name == "Git").and_then(|a| a.blob_file.clone()).unwrap();
        let gitconfig = Path::new(&std::env::var("USERPROFILE").unwrap()).join(".gitconfig");
        assert_eq!(fs::read(scratch.join(&git_blob)).unwrap(), fs::read(gitconfig).unwrap());

        let _ = fs::remove_dir_all(&scratch);
        if std::env::var_os("PFA_E2E_KEEP").is_some() {
            println!("kept backup at {}", dir.display());
            return;
        }
        fs::remove_dir_all(&dir).unwrap();
        let _ = fs::remove_dir(&plan.backup_root); // only succeeds if empty
    }

    #[test]
    fn package_splits_large_sources_and_records_the_parts_in_the_manifest() {
        let root = std::env::temp_dir().join(format!("pfa-package-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (big_dir, tiny_dir, out) = (root.join("big"), root.join("tiny"), root.join("out"));
        for d in [&big_dir, &tiny_dir, &out] {
            fs::create_dir_all(d).unwrap();
        }
        let mut x = 88_172_645_463_325_252u64; // incompressible, so output size tracks input size
        let data: Vec<u8> = (0..300_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect();
        fs::write(big_dir.join("big.bin"), &data).unwrap();
        fs::write(tiny_dir.join("note.txt"), b"hi").unwrap();

        let mut big = source(SourceKind::Custom, big_dir.to_str().unwrap(), None);
        big.label = "big".into();
        let mut tiny = source(SourceKind::Custom, tiny_dir.to_str().unwrap(), None);
        tiny.label = "tiny".into();
        let plan = BackupPlan {
            target_root: "E:\\".into(),
            backup_root: out.to_string_lossy().into_owned(),
            sources: vec![big, tiny],
            reinstall_only: vec![],
            required_bytes: 0,
            free_bytes: 0,
            problems: vec![],
            notes: vec![],
        };

        let part_size = 32 * 1024;
        let result =
            package(&plan, &out, "2026-01-01T00:00:00Z".into(), part_size, &AtomicBool::new(false), &mut |_| {}).unwrap();

        let m: BackupManifest = serde_json::from_slice(&fs::read(&result.manifest_path).unwrap()).unwrap();
        assert_eq!(m.manifest_version, manifest::MANIFEST_VERSION_SPLIT);
        let by_name = |n: &str| m.custom_paths.iter().find(|c| c.blob_file == n).unwrap();

        let big = by_name("data_big.bin");
        assert!(big.stats.blob_parts.len() >= 8, "{} parts", big.stats.blob_parts.len());
        assert!(!out.join("data_big.bin").exists());
        for (i, part) in big.stats.blob_parts.iter().enumerate() {
            assert_eq!(part.file, format!("data_big.bin.part{}", i + 1));
            assert_eq!(fs::metadata(out.join(&part.file)).unwrap().len(), part.size_bytes);
            assert!(part.size_bytes <= part_size);
        }
        assert_eq!(big.stats.compressed_size_bytes, big.stats.blob_parts.iter().map(|p| p.size_bytes).sum::<u64>());

        let tiny = by_name("data_tiny.bin");
        assert!(tiny.stats.blob_parts.is_empty() && out.join("data_tiny.bin").is_file());
        assert_eq!(result.blob_count, 2);

        // The recorded parts are enough to get every byte back.
        let restored = root.join("restored");
        let parts = compressor::part_paths(&out, &big.blob_file, &big.stats.blob_parts);
        compressor::extract_blob(&parts, &restored, true, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(fs::read(restored.join("big.bin")).unwrap(), data);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn plan_rejects_source_that_contains_destination() {
        let tmp = std::env::temp_dir();
        let root = tmp.ancestors().last().unwrap().to_string_lossy().into_owned(); // e.g. "C:\"
        let plan = build_plan(&BackupRequest { target_root: root.clone(), apps: vec![], custom_paths: vec![root] });
        assert!(plan.problems.iter().any(|p| p.contains("contains the backup destination")));
    }
}
