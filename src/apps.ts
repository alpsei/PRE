// Applications & Profiles tab: detected apps with selection toggles and their mapped profile paths.
import { $, el, formatBytes, formatCount } from "./dom";
import { analyzeDirectory, scanInstalledApps } from "./ipc";
import type { AppSelection, InstalledApp } from "./types";

interface AppEntry {
  app: InstalledApp;
  selected: boolean;
  /** Payload estimate per profile path after exclusions; undefined while measuring. */
  sizes: (string | undefined)[];
  /** Profile indexes whose exclusion list is expanded (kept across re-renders). */
  openRules: Set<number>;
}

let entries: AppEntry[] = [];
let filter = "";

export function selectedApps(): AppSelection[] {
  return entries
    .filter((e) => e.selected)
    .map((e) => ({ name: e.app.name, version: e.app.version }));
}

export function initApps() {
  $("#scan-apps").addEventListener("click", scan);
  $<HTMLInputElement>("#apps-filter").addEventListener("input", (e) => {
    filter = (e.target as HTMLInputElement).value.trim().toLowerCase();
    render();
  });
  $("#apps-select-mapped").addEventListener("click", () => {
    entries.forEach((e) => (e.selected = e.app.profile_paths.some((p) => p.exists)));
    render();
  });
  $("#apps-select-none").addEventListener("click", () => {
    entries.forEach((e) => (e.selected = false));
    render();
  });
  void scan();
}

async function scan() {
  const status = $("#apps-status");
  status.textContent = "Scanning registry…";
  try {
    const apps = await scanInstalledApps();
    // Recognized apps with a profile on disk start selected; everything else is opt-in.
    entries = apps.map((app) => ({
      app,
      selected: app.profile_paths.some((p) => p.exists),
      sizes: app.profile_paths.map(() => undefined),
      openRules: new Set<number>(),
    }));
    render();
    await measureProfiles();
  } catch (err) {
    status.textContent = `Scan failed: ${err}`;
  }
}

async function measureProfiles() {
  for (const entry of entries) {
    for (const [i, p] of entry.app.profile_paths.entries()) {
      if (!p.exists || !p.resolved) {
        entry.sizes[i] = "not found";
        continue;
      }
      try {
        const node = await analyzeDirectory(p.resolved, p.excludes);
        entry.sizes[i] = `${formatBytes(node.size_bytes)} · ${formatCount(node.file_count)} files`;
      } catch (err) {
        entry.sizes[i] = `error: ${err}`;
      }
      render();
    }
  }
}

function render() {
  const mapped = entries.filter((e) => e.app.winget_id).length;
  const selected = entries.filter((e) => e.selected).length;
  $("#apps-status").textContent =
    `${entries.length} apps detected · ${mapped} recognized · ${selected} selected`;

  const visible = entries.filter((e) => !filter || e.app.name.toLowerCase().includes(filter));
  // Recognized apps first, then alphabetical (backend order).
  visible.sort((a, b) => Number(!a.app.winget_id) - Number(!b.app.winget_id));
  $("#apps-list").replaceChildren(...visible.map(row));
}

function row(entry: AppEntry): HTMLElement {
  const { app } = entry;
  const id = `app-${entries.indexOf(entry)}`;
  const li = el("li", "flex items-start gap-3 px-4 py-3 text-sm");
  const box = el("input", "mt-1 accent-sky-500");
  box.type = "checkbox";
  box.id = id;
  box.checked = entry.selected;
  box.addEventListener("change", () => {
    entry.selected = box.checked;
    render();
  });

  const body = el("div", "min-w-0 flex-1 space-y-1");
  const head = el("div", "flex items-baseline justify-between gap-4");
  const name = el("label", "cursor-pointer font-medium", app.name);
  name.htmlFor = id;
  head.append(
    name,
    el("span", "shrink-0 text-xs text-slate-400", [app.version, app.publisher].filter(Boolean).join(" · ")),
  );
  body.append(head);

  if (app.winget_id) {
    body.append(el("div", "text-xs text-sky-400", `winget: ${app.winget_id}`));
  } else {
    body.append(el("div", "text-xs text-slate-500", "Not in rule dictionary: recorded in the manifest for manual reinstall"));
  }
  if (app.winget_id && app.profile_paths.length === 0) {
    body.append(el("div", "text-xs text-slate-500", "Reinstall only: no profile data to back up"));
  }

  app.profile_paths.forEach((p, i) => {
    const line = el("div", "flex flex-wrap items-baseline gap-x-3 font-mono text-xs");
    line.append(
      el("span", p.exists ? "text-slate-300" : "text-slate-500 line-through", p.template),
      el("span", "text-slate-400", entry.sizes[i] ?? "measuring…"),
    );
    body.append(line);
    if (p.excludes.length) {
      const details = el("details", "text-xs text-slate-400");
      details.open = entry.openRules.has(i);
      details.addEventListener("toggle", () => {
        if (details.open) entry.openRules.add(i);
        else entry.openRules.delete(i);
      });
      details.append(
        el("summary", "cursor-pointer select-none", `${p.excludes.length} exclusion rules (caches, logs)`),
        el("div", "mt-1 pl-4 font-mono", p.excludes.join(", ")),
      );
      body.append(details);
    }
  });

  li.append(box, body);
  return li;
}
