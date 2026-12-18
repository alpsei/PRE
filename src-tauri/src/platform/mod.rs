//! One interface for what differs between operating systems (ADL-0016): finding installed apps and
//! the places worth backing up. The Windows and Linux implementations are chosen at compile time, so
//! neither build contains the other's system calls.

use crate::linux_scan::ConfigRoot;
use crate::migrate::paths::Os;
use crate::models::InstalledApp;

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub trait Platform {
    fn os(&self) -> Os;
    /// Installed apps or packages, as the wizard lists them.
    fn scan_apps(&self) -> Result<Vec<InstalledApp>, String>;
    /// Settings files and folders found on this system (Linux: XDG folders and dotfiles; Windows
    /// keeps its per-app profile rules in `scanner::appdata_map`, so this is empty there).
    fn config_roots(&self) -> Vec<ConfigRoot>;
}

#[cfg(windows)]
mod windows;
#[cfg(target_os = "linux")]
mod linux;

#[cfg(windows)]
pub fn current() -> Box<dyn Platform> {
    Box::new(windows::WindowsPlatform)
}

#[cfg(target_os = "linux")]
pub fn current() -> Box<dyn Platform> {
    Box::new(linux::LinuxPlatform)
}

/// Other systems (macOS, BSD) are not supported: everything answers "not supported".
#[cfg(not(any(windows, target_os = "linux")))]
pub fn current() -> Box<dyn Platform> {
    struct Unsupported;
    impl Platform for Unsupported {
        fn os(&self) -> Os {
            Os::Linux
        }
        fn scan_apps(&self) -> Result<Vec<InstalledApp>, String> {
            Err("this operating system is not supported".into())
        }
        fn config_roots(&self) -> Vec<ConfigRoot> {
            Vec::new()
        }
    }
    Box::new(Unsupported)
}
