// Mirrors src-tauri/src/models.rs. Keep in sync when IPC payloads change.

export interface AgentInfo {
  version: string;
  os: string;
  arch: string;
}

export type RegistryHive = "HKLM" | "HKCU";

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
  profile_paths: ProfilePath[];
}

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

export type DriveKind = "fixed" | "removable" | "network";

export interface DriveInfo {
  root: string;
  label: string;
  kind: DriveKind;
  total_bytes: number;
  free_bytes: number;
  is_system: boolean;
}

export interface SkippedFile {
  path: string;
  reason: string;
}

export interface AppSelection {
  name: string;
  version: string | null;
}

export interface BackupRequest {
  target_root: string;
  apps: AppSelection[];
  custom_paths: string[];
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
  problems: string[];
  notes: string[];
}

export interface BackupProgress {
  phase: "compressing" | "finalizing";
  source_index: number;
  source_count: number;
  source_label: string;
  bytes_done: number;
  bytes_total: number;
  files_done: number;
}

export interface BackupResult {
  backup_dir: string;
  manifest_path: string;
  blob_count: number;
  file_count: number;
  original_bytes: number;
  compressed_bytes: number;
  skipped_files: SkippedFile[];
}
