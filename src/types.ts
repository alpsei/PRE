// Mirrors src-tauri/src/models.rs, pipeline.rs, preview.rs and commands.rs.
// Keep in sync when IPC payloads change.

export interface AgentInfo {
  version: string;
  os: string;
  arch: string;
}

export type RegistryHive = "HKLM" | "HKCU" | "NONE";

export interface ProfilePath {
  template: string;
  resolved: string | null;
  exists: boolean;
  excludes: string[];
}

export interface InstalledApp {
  name: string;
  version: string | null;
  publisher: string | null;
  install_location: string | null;
  estimated_size_bytes: number | null;
  hive: RegistryHive;
  registry_key: string;
  winget_id: string | null;
  /** Where the app is reinstalled from: the tag shown next to it. */
  install_source: InstallSource;
  scoop_id: string | null;
  choco_id: string | null;
  /** Linux: the id the owning package manager installs it by. */
  package_id: string | null;
  profile_paths: ProfilePath[];
}

/** `manual` = nothing automatic is known; `direct` = only a recorded installer download. */
export type InstallSource = "winget" | "scoop" | "choco" | "direct" | "apt" | "pacman" | "flatpak" | "snap" | "portable" | "manual";

export interface DirectoryNode {
  path: string;
  name: string;
  is_dir: boolean;
  size_bytes: number;
  file_count: number;
  has_subdirs: boolean;
  system_managed: boolean;
  skipped_entries: number;
  children: DirectoryNode[];
}

export interface RiskThresholds {
  large_dir_bytes: number;
  large_dir_files: number;
}

export interface UserFolder {
  key: string;
  label: string;
  path: string;
  exists: boolean;
}

export type DriveKind = "fixed" | "removable" | "network" | "unknown";

export interface DriveInfo {
  root: string;
  label: string;
  kind: DriveKind;
  total_bytes: number;
  free_bytes: number;
  /** `NTFS`, `FAT32`, `exFAT`, ...; any of them is a valid destination. */
  filesystem: string | null;
  is_system: boolean;
  /** False when the drive is mounted but could not be read in time (no media, busy, disconnecting). */
  ready: boolean;
  note: string | null;
}

export interface SkippedFile {
  path: string;
  reason: string;
}

// ---- Backup ----

export interface AppSelection {
  name: string;
  version: string | null;
  /** `https://` link to a silent `.exe` / `.msi` installer, tried after the package managers. */
  direct_url?: string | null;
  silent_args?: string | null;
  /** Pack this folder into the bundle and restore it as a portable app. */
  portable_path?: string | null;
  /** Linux: the package manager and id the app was scanned with. */
  package?: { pm: "apt" | "pacman" | "flatpak" | "snap"; id: string } | null;
}

/** Which zero-touch install files to write. Disk selection is never part of them. */
export interface UnattendRequest {
  windows: boolean;
  ubuntu: boolean;
  fedora: boolean;
  dry_run?: boolean;
  language?: string | null;
  windows_time_zone?: string | null;
  locale?: string | null;
  keyboard?: string | null;
  linux_time_zone?: string | null;
}

export interface BackupRequest {
  target_root: string;
  apps: AppSelection[];
  custom_paths: string[];
  /** Capture the dual-boot snapshot (needs administrator rights). */
  boot_guard?: boolean;
  unattend?: UnattendRequest | null;
}

export interface PlannedSource {
  kind: "app" | "custom";
  label: string;
  app_name: string | null;
  app_version: string | null;
  winget_id: string | null;
  config_path: string | null;
  path: string;
  excludes: string[];
  size_bytes: number;
  file_count: number;
}

export interface PlannedApp {
  name: string;
  version: string | null;
  winget_id: string | null;
}

export interface BackupPlan {
  target_root: string;
  backup_root: string;
  sources: PlannedSource[];
  reinstall_only: PlannedApp[];
  required_bytes: number;
  free_bytes: number;
  /** The bundle already on the drive; it stays until the new one is verified. */
  previous_bundle_bytes: number;
  /** Rough size of the new bundle; the real size is known after the build. */
  estimated_compressed_bytes: number;
  filesystem: string | null;
  /** Blobs are cut into 2 GiB parts because the destination is FAT-family. */
  fat32_split: boolean;
  problems: string[];
  notes: string[];
}

export interface BackupProgress {
  phase: "compressing" | "finalizing" | "verifying";
  source_index: number;
  source_count: number;
  source_label: string;
  bytes_done: number;
  bytes_total: number;
  files_done: number;
  verify_done: number;
  verify_total: number;
  verify_item: string | null;
}

export interface BackupResult {
  backup_dir: string;
  manifest_path: string;
  blob_count: number;
  file_count: number;
  original_bytes: number;
  compressed_bytes: number;
  skipped_files: SkippedFile[];
  agent_path: string | null;
  /** Non-fatal problems (boot snapshot not taken, answer file left alone, ...). */
  warnings: string[];
  /** Linux bootloader folders captured by the boot guard; null = not requested or failed. */
  boot_guard_loaders: string[] | null;
  unattend_files: string[];
}

// ---- Detected backups ----

export interface BackupSummary {
  backup_dir: string;
  created_at: string | null;
  app_count: number;
  data_count: number;
  original_bytes: number;
  compressed_bytes: number;
  error: string | null;
}

export interface DetectedBackups {
  launch_backup: string | null;
  backups: BackupSummary[];
}

// ---- Wizard previews (preview.rs) ----

export type TargetKind = "windows" | "ubuntu" | "fedora" | "arch";

export interface PreviewApp {
  name: string;
  winget_id: string | null;
  profile_templates: string[];
}

export type Compat = "exact_match" | "alternative_available" | "os_exclusive" | "unrecognized";

export interface ProfilePreview {
  template: string;
  migrates: boolean;
  target: string | null;
  only: string[];
  reason: string | null;
}

export interface AppPreview {
  name: string;
  winget_id: string | null;
  compat: Compat;
  install: string | null;
  alternatives: string[];
  note: string | null;
  profiles: ProfilePreview[];
}

export interface MigrationPreview {
  target: TargetKind;
  apps: AppPreview[];
  summary: { exact_match: number; alternative_available: number; os_exclusive: number; unrecognized: number };
}

export interface EfiDirPreview {
  name: string;
  backed_up: boolean;
  note: string | null;
}

export interface BootGuardPreview {
  available: boolean;
  reason: string | null;
  esp_uuid: string | null;
  efi_dirs: EfiDirPreview[];
  firmware_entries: string[];
  microsoft_untouched: boolean;
}

export interface AnswerFilePreview {
  file: string;
  family: "windows" | "ubuntu" | "fedora";
  bytes: number;
  interactive_partitioning: boolean;
  problems: string[];
}

export interface UnattendPreview {
  files: AnswerFilePreview[];
  all_interactive: boolean;
}

// ---- Restore: launch, telemetry, report (pipeline.rs, commands.rs) ----

export interface LaunchInfo {
  auto_restore: boolean;
  dry_run: boolean;
  bundle: string | null;
  target_user: string | null;
  os: string;
}

export interface AutoRestoreRequest {
  /** Let the fallback chain install Scoop when it is missing. */
  install_scoop?: boolean;
  dry_run: boolean;
  bundle: string | null;
  target_user: string | null;
}

export type Track = "gate" | "a" | "b" | "build";
export type Stage =
  | "verify"
  | "files"
  | "registry"
  | "boot_guard"
  | "wait_network"
  | "packages"
  | "extensions"
  | "finished"
  | "compress"
  | "verify_bundle";
export type ItemState = "started" | "progress" | "done" | "skipped" | "retrying" | "failed" | "waiting" | "planned";

export interface RescueInfo {
  old_uuid: string | null;
  new_uuid: string | null;
  script_path: string | null;
}

export interface TelemetryEvent {
  track: Track;
  stage: Stage;
  state: ItemState;
  item: string | null;
  detail: string | null;
  attempt: [number, number] | null;
  done: number;
  total: number;
  bytes_done: number;
  bytes_total: number;
  throughput_bps: number | null;
  items_per_min: number | null;
  eta_secs: number | null;
  rescue: RescueInfo | null;
}

export type OutcomeStatus = "done" | "planned" | "skipped" | "failed";

export interface Outcome {
  label: string;
  status: OutcomeStatus;
  detail: string;
  attempts: number;
}

export interface FileOutcome {
  label: string;
  target: string;
  status: OutcomeStatus;
  files_written: number;
  files_kept: number;
  files_filtered: number;
  detail: string;
  skipped: SkippedFile[];
}

export interface ManualItem {
  name: string;
  reason: string;
  hint: string;
}

export interface PipelineReport {
  dry_run: boolean;
  source_os: "windows" | "linux";
  target_os: "windows" | "linux";
  gate: { chunks_verified: number; bytes_verified: number; boot_files_verified: number; legacy_unchecked: boolean };
  files: FileOutcome[];
  registry: Outcome[];
  boot: { result: "not_in_bundle" | "skipped" | "recovered" | "failed"; detail?: unknown };
  packages: Outcome[];
  extensions: Outcome[];
  /** Apps nothing could install automatically: the person reinstalls these. */
  manual: ManualItem[];
  warnings: string[];
}

// ---- Local assistant (ADL-0017) ----

export interface AgentConfig {
  base_url: string;
  model: string;
  /** Always masked when it comes from the backend; send it back unchanged to keep the saved key. */
  api_key: string | null;
  timeout_secs: number;
  allow_remote: boolean;
}

export interface ConnectionTest {
  ok: boolean;
  message: string;
  models: string[];
  model_found: boolean | null;
}

export interface Pick {
  kind: "app" | "folder";
  name: string;
  reason: string;
}

export interface BackupSuggestion {
  include: Pick[];
  exclude: Pick[];
  summary: string;
  steps: number;
  truncated: boolean;
}

export interface FixProposal {
  item: string;
  action: "use_manager" | "portable" | "direct_url" | "manual";
  manager: string | null;
  url: string | null;
  silent_args: string | null;
  steps: string | null;
  reason: string;
}

export interface DiagnoseResult {
  fixes: FixProposal[];
  unaddressed: string[];
  summary: string;
  steps: number;
  truncated: boolean;
}

/** What the restore reports as failed, as the assistant reads it. */
export interface RestoreIssues {
  failures: { area: string; label: string; detail: string }[];
  manual: ManualItem[];
}
