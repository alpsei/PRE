// Typed wrappers around Rust IPC commands. The frontend never touches the OS directly.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  AgentInfo,
  BackupPlan,
  BackupProgress,
  BackupRequest,
  BackupResult,
  DetectedBackups,
  DirectoryNode,
  DriveInfo,
  InstalledApp,
  RestorePlan,
  RestoreProgress,
  RestoreReport,
  RestoreRequest,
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

/** Cancels the running backup, verification or restore. */
export const cancelJob = () => invoke<void>("cancel_job");

export const onBackupProgress = (handler: (p: BackupProgress) => void) =>
  listen<BackupProgress>("backup-progress", (e) => handler(e.payload));

export const detectBackups = () => invoke<DetectedBackups>("detect_backups");

export const verifyRestore = (request: RestoreRequest) =>
  invoke<RestorePlan>("verify_restore", { request });

export const startRestore = (request: RestoreRequest) =>
  invoke<RestoreReport>("start_restore", { request });

export const onRestoreProgress = (handler: (p: RestoreProgress) => void) =>
  listen<RestoreProgress>("restore-progress", (e) => handler(e.payload));
