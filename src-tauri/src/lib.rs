mod agent;
mod analyzer;
mod backup;
mod boot_guard;
mod cli;
mod cmdline;
mod commands;
mod compressor;
mod host;
mod linux_scan;
mod linux_storage;
mod manifest;
mod migrate;
mod models;
mod pipeline;
mod platform;
mod pkgsource;
mod preview;
mod recovery;
mod registry;
mod restore;
mod safety_guard;
mod scanner;
mod storage;
mod unattend;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // `--auto-restore`: on Windows the window opens on the restore step (unless `--headless`); on Linux
    // it runs headless (the root service has no desktop) unless `--window`.
    match cmdline::parse(std::env::args_os().skip(1)) {
        Ok(Some(cmd)) => std::process::exit(cmdline::run(cmd)),
        Ok(None) => {}
        Err(e) => {
            eprintln!("PRE: {e}\n{}", cmdline::USAGE);
            std::process::exit(cli::EXIT_USAGE);
        }
    }
    let launch = match cli::parse(std::env::args_os().skip(1)) {
        Ok(Some(args)) if cli::wants_window(&args, cli::this_os()) => Some(args),
        Ok(Some(args)) => std::process::exit(cli::run(args)),
        Ok(None) => None,
        Err(e) => {
            eprintln!("PRE: {e}\n{}", cli::USAGE);
            std::process::exit(cli::EXIT_USAGE);
        }
    };
    storage::suppress_drive_dialogs();
    tauri::Builder::default()
        .manage(commands::JobState::default())
        .manage(commands::LaunchState(launch))
        .manage(commands::RestoreControlsState::default())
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
            commands::get_launch_info,
            commands::preview_migration,
            commands::preview_boot_guard,
            commands::preview_unattend,
            commands::start_auto_restore,
            commands::control_item,
            commands::read_rescue_script,
            commands::get_agent_config,
            commands::save_agent_config,
            commands::test_agent_connection,
            commands::agent_suggest_backup,
            commands::agent_diagnose,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
