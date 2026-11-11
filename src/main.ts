import { analyzeDirectory, getAgentInfo, scanInstalledApps } from "./ipc";
import type { DirectoryNode, InstalledApp } from "./types";

const ACTIVE_TAB = ["border-sky-500", "text-slate-100"];
const INACTIVE_TAB = ["border-transparent", "text-slate-400"];

function selectTab(name: string) {
  document.querySelectorAll<HTMLButtonElement>("[data-tab]").forEach((btn) => {
    const active = btn.dataset.tab === name;
    btn.classList.add("border-b-2", "px-4", "py-3", "text-sm");
    btn.classList.remove(...(active ? INACTIVE_TAB : ACTIVE_TAB));
    btn.classList.add(...(active ? ACTIVE_TAB : INACTIVE_TAB));
    btn.setAttribute("aria-selected", String(active));
  });
  document.querySelectorAll<HTMLElement>("[data-panel]").forEach((panel) => {
    panel.classList.toggle("hidden", panel.dataset.panel !== name);
  });
}

function formatBytes(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value.toFixed(unit === 0 ? 0 : 1)} ${units[unit]}`;
}

function el(tag: string, className: string, text = ""): HTMLElement {
  const node = document.createElement(tag);
  node.className = className;
  node.textContent = text;
  return node;
}

function appRow(app: InstalledApp): HTMLElement {
  const row = el("li", "px-4 py-3 text-sm");
  const head = el("div", "flex items-baseline justify-between gap-4");
  head.append(
    el("span", "font-medium", app.name),
    el("span", "text-xs text-slate-400", [app.version, app.hive].filter(Boolean).join(" · ")),
  );
  row.append(head);
  if (app.winget_id) row.append(el("div", "text-xs text-sky-400", app.winget_id));
  for (const p of app.profile_paths) {
    const status = p.exists ? "" : " (not found)";
    row.append(el("div", "font-mono text-xs text-slate-400", p.template + status));
  }
  return row;
}

function dirRow(node: DirectoryNode): HTMLElement {
  const row = el("li", "flex justify-between gap-4 px-4 py-2 text-sm");
  row.append(
    el("span", "truncate", node.name),
    el("span", "shrink-0 text-xs text-slate-400", `${formatBytes(node.size_bytes)} · ${node.file_count} files`),
  );
  return row;
}

async function onScanApps() {
  const status = document.querySelector("#apps-status")!;
  const list = document.querySelector("#apps-list")!;
  status.textContent = "Scanning…";
  list.replaceChildren();
  try {
    const apps = await scanInstalledApps();
    const mapped = apps.filter((a) => a.winget_id).length;
    status.textContent = `${apps.length} apps detected, ${mapped} with known winget id / profile.`;
    list.replaceChildren(...apps.map(appRow));
  } catch (err) {
    status.textContent = `Scan failed: ${err}`;
  }
}

async function onAnalyze(e: Event) {
  e.preventDefault();
  const path = document.querySelector<HTMLInputElement>("#analyze-path")!.value.trim();
  const status = document.querySelector("#analyze-status")!;
  const list = document.querySelector("#analyze-list")!;
  if (!path) return;
  status.textContent = "Analyzing…";
  list.replaceChildren();
  try {
    const node = await analyzeDirectory(path);
    const skipped = node.skipped_entries ? `, ${node.skipped_entries} unreadable` : "";
    status.textContent = `${formatBytes(node.size_bytes)} in ${node.file_count} files${skipped}`;
    list.replaceChildren(...node.children.map(dirRow));
  } catch (err) {
    status.textContent = `Analyze failed: ${err}`;
  }
}

window.addEventListener("DOMContentLoaded", async () => {
  document.querySelectorAll<HTMLButtonElement>("[data-tab]").forEach((btn) => {
    btn.addEventListener("click", () => selectTab(btn.dataset.tab!));
  });
  selectTab("apps");
  document.querySelector("#scan-apps")?.addEventListener("click", onScanApps);
  document.querySelector("#analyze-form")?.addEventListener("submit", onAnalyze);

  try {
    const info = await getAgentInfo();
    document.querySelector("#agent-info")!.textContent =
      `v${info.version} · ${info.os}/${info.arch}`;
  } catch {
    // Running in a plain browser (vite dev without Tauri) — no IPC bridge.
  }
});
