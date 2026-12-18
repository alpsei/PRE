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
    /// Not a Windows app: a Linux package (no registry key).
    #[allow(dead_code)]
    None,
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
    /// Where the app is reinstalled from (the tag in the scan list).
    pub install_source: crate::pkgsource::InstallSource,
    pub scoop_id: Option<String>,
    pub choco_id: Option<String>,
    /// Linux: the id the owning package manager installs it by (`install_source` says which one).
    pub package_id: Option<String>,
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
    /// Never answered the probe, so its type is unknown.
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct DriveInfo {
    /// e.g. `D:\`
    pub root: String,
    pub label: String,
    pub kind: DriveKind,
    pub total_bytes: u64,
    pub free_bytes: u64,
    /// `NTFS`, `FAT32`, `exFAT`, ...; `None` if it could not be read. Any of them is a valid target.
    pub filesystem: Option<String>,
    /// Hosts Windows; never a valid backup target.
    pub is_system: bool,
    /// False when the drive is mounted but could not be read in time (no media, busy, disconnecting).
    /// Not-ready drives are listed so they don't silently vanish, but cannot be used.
    pub ready: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedFile {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AppSelection {
    pub name: String,
    pub version: Option<String>,
    /// Silent installer download for apps no package manager has (`https://...exe` / `.msi`).
    #[serde(default)]
    pub direct_url: Option<String>,
    #[serde(default)]
    pub silent_args: Option<String>,
    /// Pack this folder in the bundle and restore it as a portable app instead of installing.
    #[serde(default)]
    pub portable_path: Option<String>,
    /// Linux: the package manager and id the app was scanned with.
    #[serde(default)]
    pub package: Option<PackageRef>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PackageRef {
    pub pm: crate::migrate::packages::Pm,
    pub id: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct BackupRequest {
    /// Drive root, e.g. `D:\`.
    pub target_root: String,
    pub apps: Vec<AppSelection>,
    /// Absolute folder paths picked in the storage tree.
    pub custom_paths: Vec<String>,
    /// Capture the dual-boot snapshot (`boot_guard\`: Linux bootloader files, ESP UUID, firmware
    /// entries). Reads the EFI System Partition; needs administrator rights.
    #[serde(default)]
    pub boot_guard: bool,
    /// Which zero-touch install files to write next to the bundle (`None` = none).
    #[serde(default)]
    pub unattend: Option<UnattendRequest>,
}

/// Choices for the answer files. Disk selection is never part of them (always interactive).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UnattendRequest {
    /// `autounattend.xml`
    #[serde(default)]
    pub windows: bool,
    /// `autoinstall.yaml`
    #[serde(default)]
    pub ubuntu: bool,
    /// `ks.cfg`
    #[serde(default)]
    pub fedora: bool,
    /// The answer files start the restore as a rehearsal (`--dry-run`).
    #[serde(default)]
    pub dry_run: bool,
    /// Windows UI language, e.g. `en-US`.
    #[serde(default)]
    pub language: Option<String>,
    /// Windows time zone id, e.g. `UTC`.
    #[serde(default)]
    pub windows_time_zone: Option<String>,
    /// Linux locale, e.g. `en_US.UTF-8`.
    #[serde(default)]
    pub locale: Option<String>,
    /// Linux keyboard layout, e.g. `us`.
    #[serde(default)]
    pub keyboard: Option<String>,
    /// Linux time zone, e.g. `UTC`.
    #[serde(default)]
    pub linux_time_zone: Option<String>,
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
    /// Fallback install sources recorded in the manifest.
    #[serde(skip)]
    pub source: crate::manifest::AppSource,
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
    #[serde(skip)]
    pub source: crate::manifest::AppSource,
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
    /// Size of the bundle that is already on the drive; it stays until the new one is verified.
    pub previous_bundle_bytes: u64,
    /// Rough compressed size of the new bundle (the real size is only known after the build).
    pub estimated_compressed_bytes: u64,
    /// File system of the destination (`FAT32`, `NTFS`, ...).
    pub filesystem: Option<String>,
    /// Blobs are cut into 2 GiB parts because the destination is FAT-family.
    pub fat32_split: bool,
    /// Blocking issues; the backup cannot start while any exist.
    pub problems: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BackupPhase {
    Compressing,
    Finalizing,
    /// Every written chunk is re-read and compared with its blake3.
    Verifying,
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
    /// Chunks re-read so far / in total while `phase` is `verifying`.
    pub verify_done: usize,
    pub verify_total: usize,
    /// The chunk that was just verified.
    pub verify_item: Option<String>,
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
    /// Standalone copy of the agent next to the backups, for running after the format.
    pub agent_path: Option<String>,
    /// Non-fatal problems: a boot snapshot that could not be taken, an answer file that was not
    /// published because another program's file is in the way, ...
    pub warnings: Vec<String>,
    /// Non-Windows bootloader folders captured by the boot guard snapshot (`None` = not requested or failed).
    pub boot_guard_loaders: Option<Vec<String>>,
    /// Unattended-install files inside the bundle (`unattend\`) and, once committed, copied to the drive root.
    pub unattend_files: Vec<String>,
}

// ---- Restore ---------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct BackupSummary {
    pub backup_dir: String,
    pub created_at: Option<String>,
    pub app_count: usize,
    pub data_count: usize,
    pub original_bytes: u64,
    pub compressed_bytes: u64,
    /// Set when the manifest could not be read.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DetectedBackups {
    /// Backup passed on the command line or sitting next to the running exe (post-format launch).
    pub launch_backup: Option<String>,
    /// All backups found on mounted drives, newest first.
    pub backups: Vec<BackupSummary>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RestoreRequest {
    pub backup_dir: String,
    pub install_apps: bool,
    pub overwrite_existing: bool,
    pub dry_run: bool,
    /// Extract everything below this folder instead of the real locations (mock restore).
    pub sandbox_root: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RestoreItemKind {
    App,
    Custom,
}

/// One blob to extract, as verified before anything is written.
#[derive(Debug, Clone, Serialize)]
pub struct RestoreItem {
    pub kind: RestoreItemKind,
    pub label: String,
    pub blob_file: String,
    /// Where files will be written (after env expansion, profile remap and sandboxing).
    pub target_path: String,
    pub file_count: u64,
    pub original_bytes: u64,
    /// Files of a split blob, in order; empty for a single `blob_file`.
    pub parts: Vec<crate::manifest::BlobPart>,
    /// blake3 (hex) of a single-file blob as recorded in the manifest, if any.
    pub blake3: Option<String>,
    /// Blob decoded fully, checksum matched and counts agree with the manifest.
    pub verified: bool,
    /// Files that already exist at the target.
    pub existing_files: u64,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlannedInstall {
    pub id: String,
    /// Manifest entries sharing this id (multi-path apps), installed once.
    pub names: Vec<String>,
    /// First source of the chain (winget, scoop, chocolatey or a direct download).
    pub source: crate::pkgsource::InstallSource,
    /// The whole chain; not sent to the UI.
    #[serde(skip)]
    pub spec: crate::pkgsource::InstallSpec,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestorePlan {
    pub backup_dir: String,
    pub created_at: String,
    pub items: Vec<RestoreItem>,
    pub installs: Vec<PlannedInstall>,
    /// Portable apps: their folder is restored with the files, nothing is installed.
    pub portable_apps: Vec<String>,
    /// Nothing automatic is known for these (reinstall by hand).
    pub manual_apps: Vec<String>,
    pub winget_version: Option<String>,
    /// Blocking issues; nothing is restored while any exist.
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallStatus {
    Installed,
    AlreadyInstalled,
    RebootRequired,
    NotFound,
    Failed,
    Planned,
    Skipped,
    /// A portable app: its folder was restored with the files, nothing to install.
    Portable,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallResult {
    pub id: String,
    pub name: String,
    pub status: InstallStatus,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemStatus {
    Restored,
    Planned,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct ItemResult {
    pub label: String,
    pub target_path: String,
    pub status: ItemStatus,
    pub files_written: u64,
    pub files_kept: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreReport {
    pub dry_run: bool,
    pub installs: Vec<InstallResult>,
    pub items: Vec<ItemResult>,
    pub manual_apps: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RestorePhase {
    Verifying,
    Installing,
    Extracting,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreProgress {
    pub phase: RestorePhase,
    pub step: usize,
    pub total_steps: usize,
    pub label: String,
    pub bytes_done: u64,
    pub bytes_total: u64,
}
