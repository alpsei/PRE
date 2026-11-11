//! Tauri IPC command handlers. Keep these thin: delegate real work to the domain modules.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{AppHandle, Emitter, State};

use crate::models::{
    AgentInfo, BackupPlan, BackupRequest, BackupResult, DirectoryNode, DriveInfo, InstalledApp, RiskThresholds,
    UserFolder,
};
use crate::{analyzer, backup, scanner, storage};

/// Event carrying `BackupProgress` payloads while `start_backup` runs.
pub const BACKUP_PROGRESS_EVENT: &str = "backup-progress";

#[derive(Default)]
pub struct BackupState {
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

#[tauri::command]
pub fn list_user_folders() -> Vec<UserFolder> {
    storage::user_folders()
}

#[tauri::command]
pub fn list_drives() -> Vec<DriveInfo> {
    storage::list_drives()
}

#[tauri::command]
pub async fn plan_backup(request: BackupRequest) -> Result<BackupPlan, String> {
    run_blocking(move || Ok(backup::build_plan(&request))).await
}

#[tauri::command]
pub async fn start_backup(
    app: AppHandle,
    state: State<'_, BackupState>,
    request: BackupRequest,
) -> Result<BackupResult, String> {
    if state.running.swap(true, Ordering::SeqCst) {
        return Err("A backup is already running".into());
    }
    state.cancel.store(false, Ordering::SeqCst);
    let cancel = state.cancel.clone();
    let result = run_blocking(move || {
        backup::run_backup(&request, &cancel, &mut |progress| {
            let _ = app.emit(BACKUP_PROGRESS_EVENT, progress);
        })
    })
    .await;
    state.running.store(false, Ordering::SeqCst);
    result
}

#[tauri::command]
pub fn cancel_backup(state: State<'_, BackupState>) {
    state.cancel.store(true, Ordering::SeqCst);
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
        for f in list_user_folders() {
            println!("  {:<10} {} (exists: {})", f.label, f.path, f.exists);
        }
        println!("Drives:");
        for d in list_drives() {
            println!(
                "  {} {:?} {:?} free {} / {} system={}",
                d.root, d.label, d.kind, d.free_bytes, d.total_bytes, d.is_system
            );
        }
    }
}
