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
  skipped_entries: number;
  children: DirectoryNode[];
}
