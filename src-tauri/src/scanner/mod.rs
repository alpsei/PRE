//! System scanner: installed-app discovery (Registry) and AppData path mapping.

pub mod appdata_map;
#[cfg(windows)]
mod registry;

use crate::models::InstalledApp;

pub fn scan_installed_apps() -> Result<Vec<InstalledApp>, String> {
    #[cfg(windows)]
    {
        registry::scan_uninstall_keys()
    }
    #[cfg(not(windows))]
    {
        Err("installed-app scanning is only supported on Windows".into())
    }
}
