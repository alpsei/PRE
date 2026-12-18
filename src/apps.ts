// Scanned apps with their package-map compatibility for the chosen target system and their profile
// locations (step 1). Selection state lives here; the wizard reads it through `selectedApps()`.
import { el, formatBytes, formatCount, pill } from "./dom";
import { analyzeDirectory, scanInstalledApps } from "./ipc";
import type { AppPreview, AppSelection, Compat, InstalledApp, InstallSource, MigrationPreview, PreviewApp } from "./types";

interface AppEntry {
  app: InstalledApp;
  selected: boolean;
  preview: AppPreview | null;
  /** Payload estimate per profile path after exclusions; undefined while measuring. */
  sizes: (string | undefined)[];
  /** Pack the install folder into the bundle instead of reinstalling (apps no package manager has). */
  portable: boolean;
  directUrl: string;
  silentArgs: string;
}

const SOURCE_TAG: Record<InstallSource, { text: string; tone: "ok" | "caution" | "quiet"; hint: string }> = {
  winget: { text: "winget", tone: "ok", hint: "Reinstalled with winget" },
  scoop: { text: "scoop", tone: "ok", hint: "Not on winget; reinstalled with Scoop" },
  choco: { text: "choco", tone: "ok", hint: "Not on winget; reinstalled with Chocolatey when it is installed" },
  direct: { text: "direct", tone: "caution", hint: "Reinstalled from the installer link you gave" },
  apt: { text: "apt", tone: "ok", hint: "Reinstalled with apt" },
  pacman: { text: "pacman", tone: "ok", hint: "Reinstalled with pacman" },
  flatpak: { text: "flatpak", tone: "ok", hint: "Reinstalled with Flatpak" },
  snap: { text: "snap", tone: "ok", hint: "Reinstalled with Snap" },
  portable: { text: "portable", tone: "ok", hint: "Its folder is packed in the backup; nothing to install" },
  manual: { text: "manual", tone: "caution", hint: "No automatic source is known: it will be on the manual install list" },
};

const hasDirect = (e: AppEntry) => /^https:\/\/\S+\.(exe|msi)(\?\S*)?$/i.test(e.directUrl.trim());

/** The tag for one app, taking the person's portable / direct choices into account. */
function sourceOf(e: AppEntry): InstallSource {
  if (e.portable) return "portable";
  if (e.app.install_source === "manual" && hasDirect(e)) return "direct";
  return e.app.install_source;
}

let entries: AppEntry[] = [];
let filter = "";
let onChange: () => void = () => {};
let status: HTMLElement;
let list: HTMLElement;

export const selectedApps = (): AppSelection[] =>
  entries
    .filter((e) => e.selected)
    .map((e) => ({
      name: e.app.name,
      version: e.app.version,
      direct_url: !e.portable && hasDirect(e) ? e.directUrl.trim() : null,
      silent_args: !e.portable && hasDirect(e) && e.silentArgs.trim() ? e.silentArgs.trim() : null,
      portable_path: e.portable ? e.app.install_location : null,
      package: packageOf(e.app),
    }));

const NATIVE = ["apt", "pacman", "flatpak", "snap"] as const;

/** A Linux package goes back to the backend with the manager and id it was scanned with. */
function packageOf(app: InstalledApp): AppSelection["package"] {
  const pm = NATIVE.find((n) => n === app.install_source);
  return pm && app.package_id ? { pm, id: app.package_id } : null;
}

/** Selects and deselects scanned apps by name (a suggestion the person approved). Unknown names are reported back. */
export function applySelection(include: string[], exclude: string[]): { selected: number; deselected: number; missing: string[] } {
  const found = (name: string) => entries.find((e) => e.app.name.toLowerCase() === name.trim().toLowerCase());
  const out = { selected: 0, deselected: 0, missing: [] as string[] };
  for (const [names, on] of [[include, true], [exclude, false]] as const) {
    for (const name of names) {
      const e = found(name);
      if (!e) out.missing.push(name);
      else if (e.selected !== on) {
        e.selected = on;
        on ? out.selected++ : out.deselected++;
      }
    }
  }
  render();
  onChange();
  return out;
}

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
    entries = apps.map((app) => ({ app, selected: app.profile_paths.some((p) => p.exists), preview: null, sizes: app.profile_paths.map(() => undefined), portable: false, directUrl: "", silentArgs: "" }));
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
  const mapped = entries.filter((e) => e.app.install_source !== "manual").length;
  const selected = entries.filter((e) => e.selected).length;
  status.textContent = entries.length
    ? `${entries.length} apps found, ${mapped} recognized, ${selected} selected`
    : "No apps found yet.";
  const visible = entries.filter((e) => !filter || e.app.name.toLowerCase().includes(filter));
  // Recognized apps first, then alphabetical (backend order).
  visible.sort((a, b) => Number(a.app.install_source === "manual") - Number(b.app.install_source === "manual"));
  list.replaceChildren(...(visible.length ? visible.map(row) : [el("li", "empty", "No app matches that filter.")]));
}

/** Portable folder and direct installer link, for apps that no package manager has. */
function sourceControls(entry: AppEntry): HTMLElement {
  const box = el("div", "row-source");
  if (entry.app.install_location) {
    const label = el("label", "row-check");
    const portable = el("input");
    portable.type = "checkbox";
    portable.checked = entry.portable;
    portable.addEventListener("change", () => {
      entry.portable = portable.checked;
      render();
      onChange();
    });
    label.append(portable, el("span", "", ` Portable: pack its folder (${entry.app.install_location}) in the backup`));
    box.append(label);
  }
  if (!entry.portable) {
    const url = el("input", "row-input");
    url.type = "url";
    url.placeholder = "https://… installer (.exe / .msi), optional";
    url.value = entry.directUrl;
    url.setAttribute("aria-label", `Installer link for ${entry.app.name}`);
    const args = el("input", "row-input");
    args.placeholder = "Silent switches, e.g. /S";
    args.value = entry.silentArgs;
    args.setAttribute("aria-label", `Silent switches for ${entry.app.name}`);
    url.addEventListener("change", () => {
      entry.directUrl = url.value;
      render();
      onChange();
    });
    args.addEventListener("change", () => {
      entry.silentArgs = args.value;
      onChange();
    });
    box.append(url, args);
  }
  return box;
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
  const title = el("div", "row-title", app.name);
  const tag = SOURCE_TAG[sourceOf(entry)];
  title.append(" ", pill(tag.text, tag.tone, tag.hint));
  main.append(title);
  const meta = [app.version, app.publisher].filter(Boolean).join(", ");
  if (meta) main.append(el("div", "row-sub", meta));
  if (app.install_source === "manual" && !entry.portable && !hasDirect(entry)) {
    main.append(el("div", "row-sub", "No package manager is known for it; it lands on the manual install list unless you add a source below."));
  } else if (packageOf(app)) {
    main.append(el("div", "row-sub", `Reinstalled with ${app.install_source}: ${app.package_id}. If this system lacks ${app.install_source}, it is listed for manual install.`));
  } else if (app.install_source === "scoop" || app.install_source === "choco") {
    main.append(el("div", "row-sub", `Not on winget; ${app.install_source === "scoop" ? "Scoop" : "Chocolatey"}: ${app.scoop_id ?? app.choco_id}`));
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
  if (app.install_source === "manual" || app.install_source === "direct") main.append(sourceControls(entry));

  const side = el("div", "row-side");
  const label = preview ? COMPAT_LABEL[preview.compat] : null;
  if (label) side.append(pill(label.text, label.tone, label.hint));
  else if (preview) side.append(el("span", "row-sub", "Not recognized"));

  li.append(box, main, side);
  return li;
}
