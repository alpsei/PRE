// Typed wrappers around Rust IPC commands. The frontend never touches the OS directly.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  AgentInfo,
  BackupPlan,
  BackupProgress,
  BackupRequest,
  BackupResult,
  DirectoryNode,
  DriveInfo,
  InstalledApp,
  RiskThresholds,
  UserFolder,
} from "./types";

export const getAgentInfo = () => invoke<AgentInfo>("get_agent_info");

export const getRiskThresholds = () => invoke<RiskThresholds>("get_risk_thresholds");

export const scanInstalledApps = () =>
  invoke<InstalledApp[]>("scan_installed_apps");

export const analyzeDirectory = (path: string, excludes?: string[]) =>
  invoke<DirectoryNode>("analyze_directory", { path, excludes });

export const listUserFolders = () => invoke<UserFolder[]>("list_user_folders");

export const listDrives = () => invoke<DriveInfo[]>("list_drives");

export const planBackup = (request: BackupRequest) =>
  invoke<BackupPlan>("plan_backup", { request });

export const startBackup = (request: BackupRequest) =>
  invoke<BackupResult>("start_backup", { request });

export const cancelBackup = () => invoke<void>("cancel_backup");

export const onBackupProgress = (handler: (p: BackupProgress) => void) =>
  listen<BackupProgress>("backup-progress", (e) => handler(e.payload));
