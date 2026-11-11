mod analyzer;
mod commands;
mod compressor;
mod manifest;
mod models;
mod scanner;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            commands::get_agent_info,
            commands::scan_installed_apps,
            commands::analyze_directory,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
