// Typed wrappers around Rust IPC commands. The frontend never touches the OS directly.
//
// Preview mode (`npm run preview:mock`): opened in a plain browser (no Tauri) with `?mock`, every call is
// answered by `mock.ts` with sample data, so the wizard can be looked at without the real backend.
// Inside the app (`__TAURI_INTERNALS__` exists) and in normal builds the flag does nothing.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  AgentConfig,
  AgentInfo,
  AutoRestoreRequest,
  BackupPlan,
  BackupProgress,
  BackupRequest,
  BackupResult,
  BackupSuggestion,
  BootGuardPreview,
  ConnectionTest,
  DetectedBackups,
  DiagnoseResult,
  DirectoryNode,
  DriveInfo,
  InstalledApp,
  LaunchInfo,
  MigrationPreview,
  PipelineReport,
  PreviewApp,
  RestoreIssues,
  RiskThresholds,
  TargetKind,
  TelemetryEvent,
  UnattendPreview,
  UnattendRequest,
  UserFolder,
} from "./types";

// `VITE_PREVIEW` is only set by `npm run preview:mock`; in a normal build this is a constant `false`,
// so the sample data is not even part of the bundle.
export const previewMode =
  import.meta.env.VITE_PREVIEW === "1" && !("__TAURI_INTERNALS__" in window) && new URLSearchParams(location.search).has("mock");
const mock = previewMode ? import("./mock") : null;

const call = async <T>(cmd: string, args?: Record<string, unknown>): Promise<T> =>
  mock ? (await mock).invoke<T>(cmd, args ?? {}) : invoke<T>(cmd, args);

const on = async <T>(event: string, handler: (payload: T) => void): Promise<() => void> =>
  mock ? (await mock).listen<T>(event, handler) : listen<T>(event, (e) => handler(e.payload));

export const getAgentInfo = () => call<AgentInfo>("get_agent_info");
export const getLaunchInfo = () => call<LaunchInfo>("get_launch_info");
export const getRiskThresholds = () => call<RiskThresholds>("get_risk_thresholds");
export const scanInstalledApps = () => call<InstalledApp[]>("scan_installed_apps");
export const analyzeDirectory = (path: string, excludes?: string[]) => call<DirectoryNode>("analyze_directory", { path, excludes });
export const listUserFolders = () => call<UserFolder[]>("list_user_folders");
export const listDrives = () => call<DriveInfo[]>("list_drives");

export const planBackup = (request: BackupRequest) => call<BackupPlan>("plan_backup", { request });
export const startBackup = (request: BackupRequest) => call<BackupResult>("start_backup", { request });
/** Cancels the running build or restore. */
export const cancelJob = () => call<void>("cancel_job");
export const onBackupProgress = (handler: (p: BackupProgress) => void) => on<BackupProgress>("backup-progress", handler);
export const onBuildTelemetry = (handler: (e: TelemetryEvent) => void) => on<TelemetryEvent>("build-telemetry", handler);

export const previewMigration = (target: TargetKind, apps: PreviewApp[]) => call<MigrationPreview>("preview_migration", { target, apps });
export const previewBootGuard = () => call<BootGuardPreview>("preview_boot_guard");
export const previewUnattend = (request: UnattendRequest) => call<UnattendPreview>("preview_unattend", { request });

export const detectBackups = () => call<DetectedBackups>("detect_backups");
export const startAutoRestore = (request: AutoRestoreRequest) => call<PipelineReport>("start_auto_restore", { request });
export const controlItem = (label: string, action: "skip" | "retry") => call<void>("control_item", { label, action });
export const readRescueScript = (path: string) => call<string>("read_rescue_script", { path });
export const onRestoreTelemetry = (handler: (e: TelemetryEvent) => void) => on<TelemetryEvent>("restore-telemetry", handler);

// Local assistant: settings, and the two tasks that only ever return proposals.
export const getAgentConfig = () => call<AgentConfig>("get_agent_config");
export const saveAgentConfig = (input: AgentConfig) => call<AgentConfig>("save_agent_config", { input });
export const testAgentConnection = (input: AgentConfig) => call<ConnectionTest>("test_agent_connection", { input });
export const agentSuggestBackup = () => call<BackupSuggestion>("agent_suggest_backup");
export const agentDiagnose = (issues: RestoreIssues) => call<DiagnoseResult>("agent_diagnose", { issues });
