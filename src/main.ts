import { initApps } from "./apps";
import { initBackup, refreshBackup } from "./backup";
import { $ } from "./dom";
import { getAgentInfo } from "./ipc";
import { initRestore } from "./restore";
import { initStorage } from "./storage";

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
  if (name === "backup") refreshBackup();
  if (name === "restore") $("#restore-banner").classList.add("hidden");
}

window.addEventListener("DOMContentLoaded", async () => {
  document.querySelectorAll<HTMLButtonElement>("[data-tab]").forEach((btn) => {
    btn.addEventListener("click", () => selectTab(btn.dataset.tab!));
  });
  selectTab("apps");

  try {
    const info = await getAgentInfo();
    $("#agent-info").textContent = `v${info.version} · ${info.os}/${info.arch}`;
  } catch {
    // Running in a plain browser (vite dev without Tauri): no IPC bridge.
    $("#agent-info").textContent = "IPC unavailable: run via `npm run tauri dev`";
    return;
  }

  // Each tab initializes independently: one failing (e.g. a drive that won't answer) must not
  // stop the others from loading, and the failure is shown instead of being swallowed.
  const inits: [string, () => Promise<void> | void][] = [
    ["Applications", initApps],
    ["Storage tree", initStorage],
    ["Backup", initBackup],
    ["Restore", () => initRestore(selectTab)],
  ];
  const results = await Promise.allSettled(inits.map(async ([, init]) => init()));
  const failures = results.flatMap((r, i) =>
    r.status === "rejected" ? [`${inits[i][0]}: ${r.reason}`] : [],
  );
  if (failures.length) {
    const banner = $("#init-error");
    banner.textContent = `Some parts failed to load. ${failures.join(" · ")}`;
    banner.classList.remove("hidden");
  }
});
