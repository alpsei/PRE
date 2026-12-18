//! System scanner: AppData path rules (`appdata_map`) and the Windows installed-app scan. The
//! entry point for "what is installed" is `platform::current().scan_apps()`.

pub mod appdata_map;
#[cfg(windows)]
mod registry;

use crate::models::InstalledApp;

/// Windows only: the Uninstall registry keys. Other systems go through `platform`.
#[cfg(windows)]
pub fn scan_windows_apps() -> Result<Vec<InstalledApp>, String> {
    registry::scan_uninstall_keys()
}

pub fn scan_installed_apps() -> Result<Vec<InstalledApp>, String> {
    crate::platform::current().scan_apps()
}
