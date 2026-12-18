//! Windows: installed apps come from the Uninstall registry keys.

use super::Platform;
use crate::linux_scan::ConfigRoot;
use crate::migrate::paths::Os;
use crate::models::InstalledApp;

pub struct WindowsPlatform;

impl Platform for WindowsPlatform {
    fn os(&self) -> Os {
        Os::Windows
    }
    fn scan_apps(&self) -> Result<Vec<InstalledApp>, String> {
        crate::scanner::scan_windows_apps()
    }
    fn config_roots(&self) -> Vec<ConfigRoot> {
        Vec::new()
    }
}
