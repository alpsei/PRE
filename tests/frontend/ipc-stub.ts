// Stand-in for src/ipc.ts: answers from `globalThis.__stub`, records calls, never reaches Tauri.
import type {
  AgentConfig,
  BackupSuggestion,
  ConnectionTest,
  DiagnoseResult,
  DirectoryNode,
  InstalledApp,
  PipelineReport,
  RestoreIssues,
} from "../../src/types.ts";

interface Stub {
  apps: InstalledApp[];
  report: PipelineReport | null;
  calls: { cmd: string; args: unknown }[];
  /** Assistant answers. An `Error` makes the call fail with its message. */
  suggestion: BackupSuggestion | Error;
  diagnosis: DiagnoseResult | Error;
  connection: ConnectionTest;
  config: AgentConfig;
  /** Folders `analyzeDirectory` can measure, by path. */
  folders: Record<string, DirectoryNode>;
}

const noSuggestion = new Error("no model configured");
const stub = (): Stub => {
  const s = ((globalThis as unknown as { __stub: Partial<Stub> }).__stub ??= {});
  s.apps ??= [];
  s.report ??= null;
  s.calls ??= [];
  s.suggestion ??= noSuggestion;
  s.diagnosis ??= noSuggestion;
  s.connection ??= { ok: true, message: "Connected.", models: [], model_found: null };
  s.config ??= { base_url: "http://127.0.0.1:11434/v1", model: "", api_key: null, timeout_secs: 60, allow_remote: false };
  s.folders ??= {};
  return s as Stub;
};
const record = (cmd: string, args?: unknown) => stub().calls.push({ cmd, args });
const answer = <T>(v: T | Error): T => {
  if (v instanceof Error) throw v.message;
  return v;
};

export const scanInstalledApps = async () => stub().apps;
export const analyzeDirectory = async (path: string): Promise<DirectoryNode> => {
  const f = stub().folders[path];
  if (!f) throw `cannot read ${path}`;
  return f;
};
export const detectBackups = async () => ({ launch_backup: null, backups: [] });
export const startAutoRestore = async (request: unknown) => {
  record("start_auto_restore", request);
  return stub().report as PipelineReport;
};
export const cancelJob = async () => record("cancel_job");
export const controlItem = async () => {};
export const readRescueScript = async () => "";
export const onRestoreTelemetry = async () => () => {};

// Step 1 and the folder tree.
export const previewMigration = async () => ({ apps: [] }) as never;
export const getRiskThresholds = async () => ({ large_dir_bytes: 1 << 30, large_dir_files: 5000 });
export const listDrives = async () => [];
export const listUserFolders = async () => [];

// Local assistant.
export const getAgentConfig = async () => stub().config;
export const saveAgentConfig = async (input: AgentConfig) => {
  record("save_agent_config", input);
  return (stub().config = { ...input, api_key: input.api_key ? "••••••••" : null });
};
export const testAgentConnection = async (input: AgentConfig) => {
  record("test_agent_connection", input);
  return stub().connection;
};
export const agentSuggestBackup = async () => {
  record("agent_suggest_backup");
  return answer(stub().suggestion);
};
export const agentDiagnose = async (issues: RestoreIssues) => {
  record("agent_diagnose", issues);
  return answer(stub().diagnosis);
};
