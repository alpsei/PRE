//! Tauri IPC command handlers. Keep these thin: delegate real work to the domain modules.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

use crate::agent::config::{self as agent_config, AgentConfig, AgentConfigInput};
use crate::agent::tools::RestoreIssues;
use crate::agent::{self, BackupSuggestion, ConnectionTest, DiagnoseResult};
use crate::cli::{self, CliArgs};
use crate::migrate::packages::PackageMap;
use crate::models::{
    AgentInfo, BackupPhase, BackupPlan, BackupProgress, BackupRequest, BackupResult, DetectedBackups, DirectoryNode,
    DriveInfo, InstalledApp, RestorePlan, RestoreReport, RestoreRequest, RiskThresholds, UnattendRequest, UserFolder,
};
use crate::pipeline::{self, Controls, ItemState, PipelineReport, Stage, TelemetryEvent, Track};
use crate::preview::{self, BootGuardPreview, MigrationPreview, PreviewApp, TargetKind, UnattendPreview};
use crate::restore::{self, Winget};
use crate::{analyzer, backup, scanner, storage};

/// Event carrying `BackupProgress` payloads while `start_backup` runs.
pub const BACKUP_PROGRESS_EVENT: &str = "backup-progress";
/// Event carrying `RestoreProgress` payloads while `verify_restore` / `start_restore` run.
pub const RESTORE_PROGRESS_EVENT: &str = "restore-progress";
/// `TelemetryEvent`s of a backup build (throughput, ETA, per-chunk verification).
pub const BUILD_TELEMETRY_EVENT: &str = "build-telemetry";
/// `TelemetryEvent`s of the dual-track restore (Track A and Track B).
pub const RESTORE_TELEMETRY_EVENT: &str = "restore-telemetry";

/// What the window was launched with (`--auto-restore ...`), set once at startup. Empty for a normal launch.
pub struct LaunchState(pub Option<CliArgs>);

/// Skip / retry switches of the restore that is running now (a new one is made for every run).
#[derive(Default)]
pub struct RestoreControlsState(pub Mutex<Arc<Controls>>);

#[derive(Debug, Clone, Serialize)]
pub struct LaunchInfo {
    /// Started with `--auto-restore`: the wizard opens on the restore step and starts by itself.
    pub auto_restore: bool,
    pub dry_run: bool,
    pub bundle: Option<String>,
    pub target_user: Option<String>,
    /// `windows` or `linux`.
    pub os: String,
}

pub fn launch_info(args: Option<&CliArgs>, os: &str) -> LaunchInfo {
    LaunchInfo {
        auto_restore: args.is_some(),
        dry_run: args.is_some_and(|a| a.dry_run),
        bundle: args.and_then(|a| a.bundle.as_ref()).map(|p| p.to_string_lossy().into_owned()),
        target_user: args.and_then(|a| a.target_user.clone()),
        os: os.to_string(),
    }
}

#[tauri::command]
pub fn get_launch_info(state: State<'_, LaunchState>) -> LaunchInfo {
    launch_info(state.0.as_ref(), std::env::consts::OS)
}

/// One long-running job (backup, verification or restore) at a time, cancellable via `cancel_job`.
#[derive(Default)]
pub struct JobState {
    running: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}

#[tauri::command]
pub fn get_agent_info() -> AgentInfo {
    AgentInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
    }
}

#[tauri::command]
pub fn get_risk_thresholds() -> RiskThresholds {
    analyzer::RISK_THRESHOLDS
}

#[tauri::command]
pub async fn scan_installed_apps() -> Result<Vec<InstalledApp>, String> {
    run_blocking(scanner::scan_installed_apps).await
}

#[tauri::command]
pub async fn analyze_directory(path: String, excludes: Option<Vec<String>>) -> Result<DirectoryNode, String> {
    run_blocking(move || analyzer::analyze_directory(&path, &excludes.unwrap_or_default())).await
}

// Plain `fn` commands run on the main thread, so anything that touches drives or paths must be
// `async` + `run_blocking`: a slow USB drive would otherwise freeze the whole window.
#[tauri::command]
pub async fn list_user_folders() -> Result<Vec<UserFolder>, String> {
    run_blocking(|| Ok(storage::user_folders())).await
}

#[tauri::command]
pub async fn list_drives() -> Result<Vec<DriveInfo>, String> {
    run_blocking(|| Ok(storage::list_drives())).await
}

#[tauri::command]
pub async fn plan_backup(request: BackupRequest) -> Result<BackupPlan, String> {
    run_blocking(move || Ok(backup::build_plan(&request))).await
}

#[tauri::command]
pub async fn start_backup(
    app: AppHandle,
    state: State<'_, JobState>,
    request: BackupRequest,
) -> Result<BackupResult, String> {
    run_job(&state, move |cancel| {
        let mut meter = BuildMeter::new();
        backup::run_backup(&request, cancel, &mut |progress| {
            let _ = app.emit(BUILD_TELEMETRY_EVENT, meter.event(&progress));
            let _ = app.emit(BACKUP_PROGRESS_EVENT, progress);
        })
    })
    .await
}

/// Turns `BackupProgress` into the same `TelemetryEvent` the restore uses (throughput, ETA, current item).
pub struct BuildMeter {
    phase: Option<std::mem::Discriminant<BackupPhase>>,
    began: Instant,
}

impl BuildMeter {
    pub fn new() -> Self {
        BuildMeter { phase: None, began: Instant::now() }
    }

    pub fn event(&mut self, p: &BackupProgress) -> TelemetryEvent {
        let now = Instant::now();
        let phase = std::mem::discriminant(&p.phase);
        if self.phase != Some(phase) {
            // Rates are per phase: compressing and re-reading run at very different speeds.
            (self.phase, self.began) = (Some(phase), now);
        }
        let secs = now.duration_since(self.began).as_secs_f64();
        let verifying = matches!(p.phase, BackupPhase::Verifying);
        let throughput_bps = (secs > 0.0 && p.bytes_done > 0).then(|| p.bytes_done as f64 / secs);
        let eta_secs = throughput_bps.filter(|_| p.bytes_total > p.bytes_done).map(|bps| ((p.bytes_total - p.bytes_done) as f64 / bps).ceil() as u64);
        let (done, total, item) = if verifying {
            (p.verify_done, p.verify_total, p.verify_item.clone())
        } else {
            (p.source_index, p.source_count, Some(p.source_label.clone()).filter(|l| !l.is_empty()))
        };
        TelemetryEvent {
            track: Track::Build,
            stage: if verifying { Stage::VerifyBundle } else { Stage::Compress },
            state: if matches!(p.phase, BackupPhase::Finalizing) { ItemState::Started } else { ItemState::Progress },
            item,
            detail: matches!(p.phase, BackupPhase::Finalizing).then(|| "writing the agent, boot snapshot and manifest".to_string()),
            attempt: None,
            done,
            total,
            bytes_done: p.bytes_done,
            bytes_total: p.bytes_total,
            throughput_bps,
            items_per_min: None,
            eta_secs,
            rescue: None,
        }
    }
}

#[tauri::command]
pub async fn detect_backups() -> Result<DetectedBackups, String> {
    run_blocking(|| Ok(restore::detect_backups())).await
}

#[tauri::command]
pub async fn verify_restore(
    app: AppHandle,
    state: State<'_, JobState>,
    request: RestoreRequest,
) -> Result<RestorePlan, String> {
    run_job(&state, move |cancel| {
        restore::plan_restore(&request, &Winget, cancel, &mut |progress| {
            let _ = app.emit(RESTORE_PROGRESS_EVENT, progress);
        })
    })
    .await
}

#[tauri::command]
pub async fn start_restore(
    app: AppHandle,
    state: State<'_, JobState>,
    request: RestoreRequest,
) -> Result<RestoreReport, String> {
    run_job(&state, move |cancel| {
        restore::run_restore(&request, &Winget, cancel, &mut |progress| {
            let _ = app.emit(RESTORE_PROGRESS_EVENT, progress);
        })
    })
    .await
}

#[tauri::command]
pub fn cancel_job(state: State<'_, JobState>) {
    state.cancel.store(true, Ordering::SeqCst);
}

// ---- Local agent (ADL-0017): settings and the two proposal tasks ------------------------------------

/// The saved settings, with the API key masked.
#[tauri::command]
pub async fn get_agent_config() -> Result<AgentConfig, String> {
    run_blocking(|| agent_config::load().map(|c| c.masked())).await
}

#[tauri::command]
pub async fn save_agent_config(input: AgentConfigInput) -> Result<AgentConfig, String> {
    run_blocking(move || {
        let cfg = input.apply(&agent_config::load().unwrap_or_default());
        agent_config::save(&cfg)?;
        Ok(cfg.masked())
    })
    .await
}

/// Tests the values in the form (saved or not): asks the server for its model list.
#[tauri::command]
pub async fn test_agent_connection(input: AgentConfigInput) -> Result<ConnectionTest, String> {
    run_blocking(move || Ok(agent::test_connection(&input.apply(&agent_config::load().unwrap_or_default())))).await
}

#[tauri::command]
pub async fn agent_suggest_backup(state: State<'_, JobState>) -> Result<BackupSuggestion, String> {
    run_job(&state, |cancel| agent::suggest_backup(&agent_config::load()?, cancel)).await
}

#[tauri::command]
pub async fn agent_diagnose(state: State<'_, JobState>, issues: RestoreIssues) -> Result<DiagnoseResult, String> {
    run_job(&state, move |cancel| agent::diagnose(&agent_config::load()?, issues, cancel)).await
}

// ---- Wizard previews (read-only) ---------------------------------------------------------------------

#[tauri::command]
pub async fn preview_migration(target: TargetKind, apps: Vec<PreviewApp>) -> Result<MigrationPreview, String> {
    run_blocking(move || Ok(preview::preview_migration(&PackageMap::embedded(), target, &apps))).await
}

/// Lists `\EFI\*` through the real `BootOps` (mounts the EFI partition briefly; needs administrator rights).
#[tauri::command]
pub async fn preview_boot_guard() -> Result<BootGuardPreview, String> {
    run_blocking(|| {
        #[cfg(windows)]
        {
            Ok(preview::preview_boot_guard(&crate::boot_guard::windows::WindowsBootOps::new()))
        }
        #[cfg(not(windows))]
        {
            Ok(BootGuardPreview::unavailable("the boot guard snapshot is only available on Windows in this version"))
        }
    })
    .await
}

#[tauri::command]
pub async fn preview_unattend(request: UnattendRequest) -> Result<UnattendPreview, String> {
    run_blocking(move || preview::preview_unattend(&request)).await
}

// ---- Dual-track restore -----------------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct AutoRestoreRequest {
    #[serde(default)]
    pub dry_run: bool,
    /// A `\PRE_RECOVERY\` or legacy `\PostFormatBackup\` folder; omitted = look next to the program.
    #[serde(default)]
    pub bundle: Option<String>,
    #[serde(default)]
    pub target_user: Option<String>,
    /// Let the fallback chain install Scoop when it is missing (off unless the person ticks it).
    #[serde(default)]
    pub install_scoop: bool,
}

/// Runs the same pipeline as `PRE --auto-restore`, streaming `restore-telemetry` events. Track B
/// waits for the network for as long as it takes; `cancel_job` ends it.
#[tauri::command]
pub async fn start_auto_restore(
    app: AppHandle,
    state: State<'_, JobState>,
    controls_state: State<'_, RestoreControlsState>,
    request: AutoRestoreRequest,
) -> Result<PipelineReport, String> {
    let controls = Arc::new(Controls::default());
    *controls_state.0.lock().map_err(|_| "internal error".to_string())? = controls.clone();
    let args = CliArgs {
        dry_run: request.dry_run,
        bundle: request.bundle.filter(|b| !b.trim().is_empty()).map(PathBuf::from),
        target_user: request.target_user.filter(|u| !u.trim().is_empty()),
        install_scoop: request.install_scoop,
        ..Default::default()
    };
    crate::pkgsource::set_bootstrap_scoop(args.install_scoop);
    run_job(&state, move |cancel| {
        let (inv, env) = cli::resolve(&args)?;
        let opts = cli::pipeline_options(&inv, env);
        cli::with_real_deps(&opts.target, inv.target_user.as_deref(), &controls, |deps| {
            pipeline::run(&opts, deps, cancel, &mut |event| {
                let _ = app.emit(RESTORE_TELEMETRY_EVENT, event);
            })
            .map_err(|e| e.to_string())
        })
    })
    .await
}

/// The Skip and Retry buttons of Track B. `label` is the telemetry `item`.
#[tauri::command]
pub fn control_item(controls_state: State<'_, RestoreControlsState>, label: String, action: String) -> Result<(), String> {
    let controls = controls_state.0.lock().map_err(|_| "internal error".to_string())?.clone();
    match action.as_str() {
        "skip" => controls.skip(&label),
        "retry" => controls.retry_now(&label),
        other => return Err(format!("unknown action {other:?}")),
    }
    Ok(())
}

const RESCUE_SCRIPT_MAX_BYTES: u64 = 64 * 1024;

/// Reads `boot_guard\fix_fstab_uuid.sh` for display. Only that file name, only inside a `boot_guard`
/// folder, only small files: this is not a general file reader.
pub fn read_rescue_script_at(path: &Path) -> Result<String, String> {
    let file = path.canonicalize().map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let in_boot_guard = file.parent().and_then(|p| p.file_name()).is_some_and(|n| n.eq_ignore_ascii_case(crate::boot_guard::BOOT_GUARD_DIR));
    let right_name = file.file_name().is_some_and(|n| n.eq_ignore_ascii_case(crate::boot_guard::RESCUE_SCRIPT));
    if !in_boot_guard || !right_name {
        return Err("only the generated rescue script can be shown".into());
    }
    let meta = std::fs::metadata(&file).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > RESCUE_SCRIPT_MAX_BYTES {
        return Err("the rescue script is not a small regular file".into());
    }
    std::fs::read_to_string(&file).map_err(|e| format!("cannot read the rescue script: {e}"))
}

#[tauri::command]
pub async fn read_rescue_script(path: String) -> Result<String, String> {
    run_blocking(move || read_rescue_script_at(Path::new(&path))).await
}

async fn run_job<T: Send + 'static>(
    state: &JobState,
    job: impl FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    if state.running.swap(true, Ordering::SeqCst) {
        return Err("Another backup or restore task is already running".into());
    }
    state.cancel.store(false, Ordering::SeqCst);
    let cancel = state.cancel.clone();
    let result = run_blocking(move || job(&cancel)).await;
    state.running.store(false, Ordering::SeqCst);
    result
}

/// Registry and filesystem work blocks; keep it off the async runtime's worker threads.
async fn run_blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(job)
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_info_reflects_the_command_line() {
        let none = launch_info(None, "windows");
        assert!(!none.auto_restore && !none.dry_run && none.bundle.is_none());
        let args = CliArgs { dry_run: true, bundle: Some(PathBuf::from(r"E:\PRE_RECOVERY")), target_user: Some("bob".into()), ..Default::default() };
        let info = launch_info(Some(&args), "linux");
        assert!(info.auto_restore && info.dry_run && info.os == "linux");
        assert_eq!((info.bundle.as_deref(), info.target_user.as_deref()), (Some(r"E:\PRE_RECOVERY"), Some("bob")));
    }

    #[test]
    fn only_the_generated_rescue_script_can_be_read() {
        let tmp = tempfile::tempdir().unwrap();
        let guard = tmp.path().join("boot_guard");
        std::fs::create_dir_all(&guard).unwrap();
        std::fs::write(guard.join("fix_fstab_uuid.sh"), "#!/bin/sh\necho fix\n").unwrap();
        std::fs::write(guard.join("snapshot.json"), "{}").unwrap();
        std::fs::write(tmp.path().join("fix_fstab_uuid.sh"), "outside boot_guard").unwrap();

        assert_eq!(read_rescue_script_at(&guard.join("fix_fstab_uuid.sh")).unwrap(), "#!/bin/sh\necho fix\n");
        for bad in [guard.join("snapshot.json"), tmp.path().join("fix_fstab_uuid.sh"), guard.join("..").join("fix_fstab_uuid.sh"), guard.join("missing.sh")] {
            assert!(read_rescue_script_at(&bad).is_err(), "{}", bad.display());
        }
        std::fs::write(guard.join("fix_fstab_uuid.sh"), vec![b'x'; 70_000]).unwrap();
        assert!(read_rescue_script_at(&guard.join("fix_fstab_uuid.sh")).unwrap_err().contains("small regular file"));
    }

    #[test]
    fn build_telemetry_reports_rates_per_phase() {
        let mut meter = BuildMeter::new();
        let base = BackupProgress {
            phase: BackupPhase::Compressing,
            source_index: 1,
            source_count: 4,
            source_label: "Git".into(),
            bytes_done: 0,
            bytes_total: 1000,
            files_done: 0,
            verify_done: 0,
            verify_total: 0,
            verify_item: None,
        };
        let first = meter.event(&base);
        assert_eq!((first.track, first.stage, first.done, first.total), (Track::Build, Stage::Compress, 1, 4));
        assert_eq!(first.item.as_deref(), Some("Git"));
        assert!(first.throughput_bps.is_none(), "no bytes yet");

        std::thread::sleep(std::time::Duration::from_millis(20));
        let mid = meter.event(&BackupProgress { bytes_done: 500, ..base.clone() });
        assert!(mid.throughput_bps.unwrap() > 0.0 && mid.eta_secs.is_some());

        let verify = meter.event(&BackupProgress {
            phase: BackupPhase::Verifying,
            verify_done: 2,
            verify_total: 3,
            verify_item: Some("app_git.bin".into()),
            bytes_done: 10,
            bytes_total: 30,
            ..base.clone()
        });
        assert_eq!((verify.stage, verify.done, verify.total, verify.item.as_deref()), (Stage::VerifyBundle, 2, 3, Some("app_git.bin")));
        assert!(verify.throughput_bps.is_none() || verify.throughput_bps.unwrap() >= 0.0);
        assert!(serde_json::to_string(&verify).unwrap().contains("\"track\":\"build\""));
    }

    /// Runs the real commands against this machine. `cargo test -- --ignored --nocapture`
    #[test]
    #[ignore = "reads the host registry and filesystem"]
    fn host_smoke() {
        let apps = tauri::async_runtime::block_on(scan_installed_apps()).unwrap();
        let mapped: Vec<_> = apps.iter().filter(|a| a.winget_id.is_some()).collect();
        println!("{} installed apps, {} mapped to winget ids", apps.len(), mapped.len());
        for app in &mapped {
            println!("  {} -> {}", app.name, app.winget_id.as_deref().unwrap());
            for p in &app.profile_paths {
                println!("      {} (exists: {})", p.template, p.exists);
            }
        }
        assert!(!apps.is_empty());

        let appdata = std::env::var("APPDATA").unwrap();
        let node = tauri::async_runtime::block_on(analyze_directory(appdata, None)).unwrap();
        println!(
            "\n{}: {} bytes, {} files, {} skipped",
            node.path, node.size_bytes, node.file_count, node.skipped_entries
        );
        for child in node.children.iter().take(5) {
            println!("  {:>14} bytes  {}", child.size_bytes, child.name);
        }
        assert!(node.file_count > 0);

        println!("\nUser folders:");
        for f in tauri::async_runtime::block_on(list_user_folders()).unwrap() {
            println!("  {:<10} {} (exists: {})", f.label, f.path, f.exists);
        }
        println!("Drives:");
        for d in tauri::async_runtime::block_on(list_drives()).unwrap() {
            println!(
                "  {} {:?} {:?} free {} / {} system={} ready={} {}",
                d.root,
                d.label,
                d.kind,
                d.free_bytes,
                d.total_bytes,
                d.is_system,
                d.ready,
                d.note.as_deref().unwrap_or("")
            );
        }
    }
}
