//! IPC payload types shared with the frontend (mirrored in `src/types.ts`).

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct AgentInfo {
    pub version: String,
    pub os: String,
    pub arch: String,
}

/// Registry hive an installed app was discovered under.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum RegistryHive {
    Hklm,
    Hkcu,
}

/// A config/profile location for an app, from the AppData rule dictionary.
#[derive(Debug, Clone, Serialize)]
pub struct ProfilePath {
    /// Portable form stored in the manifest, e.g. `%APPDATA%\Code\User`.
    pub template: String,
    /// Expanded for the current user; `None` if the env var is missing.
    pub resolved: Option<String>,
    pub exists: bool,
    /// Directory names skipped at any depth under this path (caches, logs).
    pub excludes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstalledApp {
    pub name: String,
    pub version: Option<String>,
    pub publisher: Option<String>,
    pub install_location: Option<String>,
    /// From the `EstimatedSize` registry value (reported in KB, converted to bytes).
    pub estimated_size_bytes: Option<u64>,
    pub hive: RegistryHive,
    /// Subkey name under `...\CurrentVersion\Uninstall`.
    pub registry_key: String,
    /// Winget package id, when the app matches a known rule.
    pub winget_id: Option<String>,
    pub profile_paths: Vec<ProfilePath>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirectoryNode {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    /// Total logical size of all files below this node.
    pub size_bytes: u64,
    pub file_count: u64,
    /// Whether this directory contains subdirectories (for lazy tree expansion).
    pub has_subdirs: bool,
    /// Entries that could not be read (access denied, vanished during the walk).
    pub skipped_entries: u64,
    /// Immediate subdirectories, largest first. Only filled for the analyzed root.
    pub children: Vec<DirectoryNode>,
}
