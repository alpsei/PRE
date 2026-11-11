//! IPC payload types shared with the frontend (mirrored in `src/types.ts`).

use serde::{Deserialize, Serialize};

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
    /// OS-owned folders (e.g. `C:\Windows`) that a reinstall recreates; exempt from risk warnings.
    pub system_managed: bool,
    /// Entries that could not be read (access denied, vanished during the walk).
    pub skipped_entries: u64,
    /// Immediate subdirectories, largest first. Only filled for the analyzed root.
    pub children: Vec<DirectoryNode>,
}

/// Failsafe thresholds (CLAUDE.md rule 4): unselected folders at or above either value are flagged.
#[derive(Debug, Clone, Serialize)]
pub struct RiskThresholds {
    pub large_dir_bytes: u64,
    pub large_dir_files: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UserFolder {
    pub key: String,
    pub label: String,
    pub path: String,
    pub exists: bool,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
}

#[derive(Debug, Clone, Serialize)]
pub struct DriveInfo {
    /// e.g. `D:\`
    pub root: String,
    pub label: String,
    pub kind: DriveKind,
    pub total_bytes: u64,
    pub free_bytes: u64,
    /// Hosts Windows; never a valid backup target.
    pub is_system: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedFile {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AppSelection {
    pub name: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BackupRequest {
    /// Drive root, e.g. `D:\`.
    pub target_root: String,
    pub apps: Vec<AppSelection>,
    /// Absolute folder paths picked in the storage tree.
    pub custom_paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    App,
    Custom,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlannedSource {
    pub kind: SourceKind,
    pub label: String,
    pub app_name: Option<String>,
    pub app_version: Option<String>,
    pub winget_id: Option<String>,
    /// `%ENVVAR%` template for app profiles.
    pub config_path: Option<String>,
    pub path: String,
    pub excludes: Vec<String>,
    pub size_bytes: u64,
    pub file_count: u64,
}

/// Selected app with nothing to package; restored by winget reinstall only.
#[derive(Debug, Clone, Serialize)]
pub struct PlannedApp {
    pub name: String,
    pub version: Option<String>,
    pub winget_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupPlan {
    pub target_root: String,
    /// Parent folder; each run creates a timestamped subfolder inside it.
    pub backup_root: String,
    pub sources: Vec<PlannedSource>,
    pub reinstall_only: Vec<PlannedApp>,
    /// Uncompressed size of all sources plus a safety margin.
    pub required_bytes: u64,
    pub free_bytes: u64,
    /// Blocking issues; the backup cannot start while any exist.
    pub problems: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BackupPhase {
    Compressing,
    Finalizing,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupProgress {
    pub phase: BackupPhase,
    pub source_index: usize,
    pub source_count: usize,
    pub source_label: String,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub files_done: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupResult {
    pub backup_dir: String,
    pub manifest_path: String,
    pub blob_count: usize,
    pub file_count: u64,
    pub original_bytes: u64,
    pub compressed_bytes: u64,
    /// Files that were locked/unreadable or changed while being read.
    pub skipped_files: Vec<SkippedFile>,
}
