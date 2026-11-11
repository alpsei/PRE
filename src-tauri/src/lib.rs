mod analyzer;
mod backup;
mod commands;
mod compressor;
mod manifest;
mod models;
mod restore;
mod scanner;
mod storage;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    storage::suppress_drive_dialogs();
    tauri::Builder::default()
        .manage(commands::JobState::default())
        .invoke_handler(tauri::generate_handler![
            commands::get_agent_info,
            commands::get_risk_thresholds,
            commands::scan_installed_apps,
            commands::analyze_directory,
            commands::list_user_folders,
            commands::list_drives,
            commands::plan_backup,
            commands::start_backup,
            commands::detect_backups,
            commands::verify_restore,
            commands::start_restore,
            commands::cancel_job,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
