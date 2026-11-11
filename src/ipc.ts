// Typed wrappers around Rust IPC commands. The frontend never touches the OS directly.
import { invoke } from "@tauri-apps/api/core";
import type { AgentInfo, DirectoryNode, InstalledApp } from "./types";

export const getAgentInfo = () => invoke<AgentInfo>("get_agent_info");

export const scanInstalledApps = () =>
  invoke<InstalledApp[]>("scan_installed_apps");

export const analyzeDirectory = (path: string, excludes?: string[]) =>
  invoke<DirectoryNode>("analyze_directory", { path, excludes });
