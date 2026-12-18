//! Linux: packages of apt, pacman, flatpak and snap, plus XDG folders and dotfiles.
//! The parsing is in `linux_scan` (tested everywhere); this file only binds it to the real system.

use super::Platform;
use crate::linux_scan::{self, ConfigRoot, SystemRunner};
use crate::migrate::paths::Os;
use crate::models::InstalledApp;

pub struct LinuxPlatform;

impl Platform for LinuxPlatform {
    fn os(&self) -> Os {
        Os::Linux
    }
    fn scan_apps(&self) -> Result<Vec<InstalledApp>, String> {
        let packages = linux_scan::scan_packages(&SystemRunner);
        if packages.is_empty() {
            return Err("no supported package manager (apt, pacman, flatpak, snap) was found".into());
        }
        Ok(linux_scan::to_installed_apps(&packages))
    }
    fn config_roots(&self) -> Vec<ConfigRoot> {
        linux_scan::real_config_roots()
    }
}
