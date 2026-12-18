// Stand-in for src/ipc.ts: answers from `globalThis.__stub`, records calls, never reaches Tauri.
import type { DirectoryNode, InstalledApp, PipelineReport } from "../../src/types.ts";

interface Stub {
  apps: InstalledApp[];
  report: PipelineReport | null;
  calls: { cmd: string; args: unknown }[];
}
const stub = (): Stub => ((globalThis as unknown as { __stub: Stub }).__stub ??= { apps: [], report: null, calls: [] });

export const scanInstalledApps = async () => stub().apps;
export const analyzeDirectory = async (): Promise<DirectoryNode> => {
  throw new Error("not used in these tests");
};
export const detectBackups = async () => ({ launch_backup: null, backups: [] });
export const startAutoRestore = async (request: unknown) => {
  stub().calls.push({ cmd: "start_auto_restore", args: request });
  return stub().report as PipelineReport;
};
export const cancelJob = async () => {};
export const controlItem = async () => {};
export const readRescueScript = async () => "";
export const onRestoreTelemetry = async () => () => {};
