// Scanned apps with their package-map compatibility for the chosen target system and their profile
// locations (step 1). Selection state lives here; the wizard reads it through `selectedApps()`.
import { el, formatBytes, formatCount, pill } from "./dom";
import { analyzeDirectory, scanInstalledApps } from "./ipc";
import type { AppPreview, AppSelection, Compat, InstalledApp, MigrationPreview, PreviewApp } from "./types";

interface AppEntry {
  app: InstalledApp;
  selected: boolean;
  preview: AppPreview | null;
  /** Payload estimate per profile path after exclusions; undefined while measuring. */
  sizes: (string | undefined)[];
}

let entries: AppEntry[] = [];
let filter = "";
let onChange: () => void = () => {};
let status: HTMLElement;
let list: HTMLElement;

export const selectedApps = (): AppSelection[] => entries.filter((e) => e.selected).map((e) => ({ name: e.app.name, version: e.app.version }));

/** What the migration preview needs to know about every scanned app. */
export const previewInput = (): PreviewApp[] =>
  entries.map((e) => ({ name: e.app.name, winget_id: e.app.winget_id, profile_templates: e.app.profile_paths.map((p) => p.template) }));

export function applyPreview(preview: MigrationPreview) {
  // The preview answers in the order it was asked.
  preview.apps.forEach((p, i) => {
    if (entries[i]) entries[i].preview = p;
  });
  render();
}

export function mountApps(container: HTMLElement, changed: () => void) {
  onChange = changed;
  const tools = el("div", "field-row");
  const search = el("input", "field");
  search.placeholder = "Filter apps";
  search.setAttribute("aria-label", "Filter apps");
  search.addEventListener("input", () => {
    filter = search.value.trim().toLowerCase();
    render();
  });
  const recognized = el("button", "btn btn-small", "Select recognized");
  recognized.type = "button";
  recognized.addEventListener("click", () => {
    entries.forEach((e) => (e.selected = e.app.profile_paths.some((p) => p.exists)));
    render();
    onChange();
  });
  const none = el("button", "btn btn-small", "Select none");
  none.type = "button";
  none.addEventListener("click", () => {
    entries.forEach((e) => (e.selected = false));
    render();
    onChange();
  });
  const rescan = el("button", "btn btn-small", "Scan again");
  rescan.type = "button";
  rescan.addEventListener("click", () => void scan());
  tools.append(search, recognized, none, rescan);

  status = el("p", "hint small");
  list = el("ul", "rows");
  container.append(tools, status, list);
  void scan();
}

async function scan() {
  status.textContent = "Scanning installed apps…";
  try {
    const apps = await scanInstalledApps();
    // Recognized apps with a profile on disk start selected; everything else is opt-in.
    entries = apps.map((app) => ({ app, selected: app.profile_paths.some((p) => p.exists), preview: null, sizes: app.profile_paths.map(() => undefined) }));
    render();
    onChange();
    await measureProfiles();
  } catch (err) {
    status.textContent = `The scan failed: ${err}`;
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
        entry.sizes[i] = `${formatBytes(node.size_bytes)}, ${formatCount(node.file_count)} files`;
      } catch (err) {
        entry.sizes[i] = `could not be measured (${err})`;
      }
      render();
    }
  }
}

const COMPAT_LABEL: Record<Compat, { text: string; tone: "ok" | "caution" | "quiet"; hint: string } | null> = {
  exact_match: { text: "Exact match", tone: "ok", hint: "ExactMatch: the same app has a package on the target system" },
  alternative_available: { text: "Alternative available", tone: "caution", hint: "AlternativeAvailable: no package, but a substitute exists" },
  os_exclusive: { text: "Windows only", tone: "quiet", hint: "OsExclusive: no equivalent on the target system" },
  unrecognized: null,
};

function render() {
  const mapped = entries.filter((e) => e.app.winget_id).length;
  const selected = entries.filter((e) => e.selected).length;
  status.textContent = entries.length
    ? `${entries.length} apps found, ${mapped} recognized, ${selected} selected`
    : "No apps found yet.";
  const visible = entries.filter((e) => !filter || e.app.name.toLowerCase().includes(filter));
  // Recognized apps first, then alphabetical (backend order).
  visible.sort((a, b) => Number(!a.app.winget_id) - Number(!b.app.winget_id));
  list.replaceChildren(...(visible.length ? visible.map(row) : [el("li", "empty", "No app matches that filter.")]));
}

function row(entry: AppEntry): HTMLElement {
  const { app, preview } = entry;
  const li = el("li", "row");
  const box = el("input");
  box.type = "checkbox";
  box.checked = entry.selected;
  box.setAttribute("aria-label", `Back up ${app.name}`);
  box.addEventListener("change", () => {
    entry.selected = box.checked;
    render();
    onChange();
  });

  const main = el("div", "row-main");
  main.append(el("div", "row-title", app.name));
  const meta = [app.version, app.publisher].filter(Boolean).join(", ");
  if (meta) main.append(el("div", "row-sub", meta));
  if (!app.winget_id) {
    main.append(el("div", "row-sub", "Not in the rule dictionary; it is listed so you can reinstall it by hand."));
  } else if (app.profile_paths.length === 0) {
    main.append(el("div", "row-sub", "Reinstall only: there is no profile data to back up."));
  }
  if (preview?.install && preview.install !== "winget") main.append(el("div", "row-sub", `On the target: ${preview.install}`));
  if (preview && preview.alternatives.length) main.append(el("div", "row-sub", `Alternatives: ${preview.alternatives.join("; ")}`));
  if (preview?.note && preview.compat !== "exact_match") main.append(el("div", "row-sub", preview.note));

  const lines = el("ul", "row-lines");
  app.profile_paths.forEach((p, i) => {
    const li2 = el("li");
    li2.append(el("span", "mono", p.template), el("span", "", entry.sizes[i] ?? "measuring…"));
    const verdict = preview?.profiles[i];
    if (verdict?.migrates && verdict.target && verdict.target !== p.template) {
      const only = verdict.only.length ? ` (only ${verdict.only.join(", ")})` : "";
      li2.append(el("span", "", `goes to ${verdict.target}${only}`));
    } else if (verdict && !verdict.migrates) {
      li2.append(el("span", "stays", `stays behind: ${verdict.reason ?? "no equivalent"}`));
    }
    lines.append(li2);
  });
  if (app.profile_paths.length) main.append(lines);

  const side = el("div", "row-side");
  const label = preview ? COMPAT_LABEL[preview.compat] : null;
  if (label) side.append(pill(label.text, label.tone, label.hint));
  else if (preview) side.append(el("span", "row-sub", "Not recognized"));

  li.append(box, main, side);
  return li;
}
