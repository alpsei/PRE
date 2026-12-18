// Sample-data backend for the browser preview (`?mock`). It is only reached from ipc.ts when the page
// runs outside Tauri, so it can never answer for the real app. Nothing here touches a computer.
//
// Query switches: `autorestore` (open on the restore step and start it), `dry` (with autorestore:
// simulate), `scenario=uuid` (the boot partition ID changed), `scenario=damaged` (a chunk fails the
// checksum), `scenario=offline` (stay offline for a long while).
import type {
  AppPreview,
  BackupPlan,
  BackupRequest,
  BackupResult,
  Compat,
  DirectoryNode,
  DriveInfo,
  InstalledApp,
  ItemState,
  MigrationPreview,
  PipelineReport,
  PreviewApp,
  Stage,
  TargetKind,
  TelemetryEvent,
  Track,
  UnattendRequest,
} from "./types";

const q = new URLSearchParams(location.search);
const scenario = q.get("scenario");
const GIB = 1024 ** 3;
const MIB = 1024 ** 2;

const bus = new Map<string, Set<(p: never) => void>>();
export function listen<T>(event: string, handler: (payload: T) => void): () => void {
  const set = bus.get(event) ?? new Set();
  set.add(handler as (p: never) => void);
  bus.set(event, set);
  return () => set.delete(handler as (p: never) => void);
}
const emit = (event: string, payload: unknown) => bus.get(event)?.forEach((h) => h(payload as never));
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

let cancelled = false;
const skipped = new Set<string>();
const retried = new Set<string>();

// ---- Sample machine ----------------------------------------------------------------------------------------

const app = (name: string, winget: string | null, publisher: string, templates: string[], version = "1.0"): InstalledApp => ({
  name,
  version,
  publisher,
  install_location: null,
  estimated_size_bytes: null,
  hive: "HKLM",
  registry_key: name,
  winget_id: winget,
  install_source: winget ? "winget" : "manual",
  scoop_id: null,
  choco_id: null,
  package_id: null,
  profile_paths: templates.map((template) => ({ template, resolved: template.replace("%APPDATA%", "C:\\Users\\you\\AppData\\Roaming"), exists: true, excludes: ["Cache", "logs"] })),
});

const APPS: InstalledApp[] = [
  { ...app("Everything 1.4.1", null, "voidtools", []), install_source: "scoop", scoop_id: "extras/everything", choco_id: "everything" },
  { ...app("PortableCalc", null, "Some Dev", []), install_location: String.raw`D:\Tools\PortableCalc` },
  app("Visual Studio Code", "Microsoft.VisualStudioCode", "Microsoft", [String.raw`%APPDATA%\Code\User`], "1.95.0"),
  app("Git", "Git.Git", "The Git Development Community", [String.raw`%USERPROFILE%\.gitconfig`], "2.47.0"),
  app("Google Chrome", "Google.Chrome", "Google", [String.raw`%LOCALAPPDATA%\Google\Chrome\User Data`], "130.0"),
  app("Mozilla Firefox", "Mozilla.Firefox", "Mozilla", [String.raw`%APPDATA%\Mozilla\Firefox`], "132.0"),
  app("Notepad++", "Notepad++.Notepad++", "Don Ho", [], "8.7"),
  app("Microsoft PowerToys", "Microsoft.PowerToys", "Microsoft", [], "0.86"),
  app("VLC media player", "VideoLAN.VLC", "VideoLAN", [], "3.0.21"),
  app("7-Zip", "7zip.7zip", "Igor Pavlov", [], "24.08"),
  app("OBS Studio", "OBSProject.OBSStudio", "OBS Project", [String.raw`%APPDATA%\obs-studio`], "30.2"),
  app("Contoso Payroll Tool", null, "Contoso", [], "4.2"),
];

const hash = (s: string) => [...s].reduce((n, c) => (n * 31 + c.charCodeAt(0)) >>> 0, 7);
const FOLDER_SIZES: Record<string, [number, number]> = {
  Documents: [4.2 * GIB, 8200],
  Pictures: [9.6 * GIB, 3100],
  Desktop: [310 * MIB, 140],
  Downloads: [14.3 * GIB, 920],
};

function node(path: string, name: string, depth = 0): DirectoryNode {
  const [bytes, files] = FOLDER_SIZES[name] ?? [((hash(path) % 900) + 20) * MIB, (hash(path) % 400) + 5];
  return {
    path,
    name,
    is_dir: true,
    size_bytes: bytes,
    file_count: files,
    has_subdirs: depth < 1,
    system_managed: false,
    skipped_entries: 0,
    children: depth < 1 ? ["Projects", "Archive", "Notes"].map((n) => node(`${path}\\${n}`, n, depth + 1)) : [],
  };
}

const DRIVES: DriveInfo[] = [
  { root: "C:\\", label: "Windows", kind: "fixed", total_bytes: 476 * GIB, free_bytes: 110 * GIB, filesystem: "NTFS", is_system: true, ready: true, note: null },
  { root: "D:\\", label: "Data", kind: "fixed", total_bytes: 931 * GIB, free_bytes: 400 * GIB, filesystem: "NTFS", is_system: false, ready: true, note: null },
  { root: "E:\\", label: "USB STICK", kind: "removable", total_bytes: 29.8 * GIB, free_bytes: 24 * GIB, filesystem: "FAT32", is_system: false, ready: true, note: null },
  { root: "F:\\", label: "BACKUP", kind: "removable", total_bytes: 119 * GIB, free_bytes: 90 * GIB, filesystem: "exFAT", is_system: false, ready: true, note: null },
];

// ---- Previews ---------------------------------------------------------------------------------------------------

const LINUX: Record<string, { compat: Compat; install?: (t: TargetKind) => string; alternatives?: string[]; note?: string }> = {
  "Microsoft.VisualStudioCode": { compat: "exact_match", install: () => "flatpak com.visualstudio.code" },
  "Git.Git": { compat: "exact_match", install: (t) => `${{ ubuntu: "apt", fedora: "dnf", arch: "pacman", windows: "winget" }[t]} git` },
  "Google.Chrome": { compat: "exact_match", install: () => "flatpak com.google.Chrome" },
  "Mozilla.Firefox": { compat: "exact_match", install: (t) => `${{ ubuntu: "apt", fedora: "dnf", arch: "pacman", windows: "winget" }[t]} firefox` },
  "Notepad++.Notepad++": { compat: "alternative_available", alternatives: ["wine: run it with Wine", "flatpak: org.notepadqq.Notepadqq"], note: "No native package." },
  "Microsoft.PowerToys": { compat: "os_exclusive", note: "Windows-only utility." },
  "VideoLAN.VLC": { compat: "exact_match", install: (t) => `${{ ubuntu: "apt", fedora: "dnf", arch: "pacman", windows: "winget" }[t]} vlc` },
  "7zip.7zip": { compat: "exact_match", install: (t) => `${{ ubuntu: "apt p7zip-full", fedora: "dnf p7zip", arch: "pacman 7zip", windows: "winget" }[t]}` },
  "OBSProject.OBSStudio": { compat: "exact_match", install: (t) => `${{ ubuntu: "apt", fedora: "dnf", arch: "pacman", windows: "winget" }[t]} obs-studio` },
};

function previewProfile(template: string, target: TargetKind) {
  if (target === "windows") return { template, migrates: true, target: template, only: [], reason: null };
  const rules: [RegExp, string, string[]][] = [
    [/Code\\User$/, "~/.config/Code/User", ["settings.json", "keybindings.json", "snippets", "tasks.json"]],
    [/\.gitconfig$/, "~/.gitconfig", []],
    [/Chrome\\User Data$/, "~/.config/google-chrome", ["Default/Bookmarks"]],
    [/obs-studio$/, "~/.config/obs-studio", ["basic/profiles", "basic/scenes"]],
  ];
  const hit = rules.find(([re]) => re.test(template));
  return hit
    ? { template, migrates: true, target: hit[1], only: hit[2], reason: null }
    : { template, migrates: false, target: null, only: [], reason: "no known equivalent on the other operating system" };
}

function previewMigration(target: TargetKind, apps: PreviewApp[]): MigrationPreview {
  const out: AppPreview[] = apps.map((a) => {
    const entry = a.winget_id ? LINUX[a.winget_id] : undefined;
    const compat: Compat = target === "windows" ? (a.winget_id ? "exact_match" : "unrecognized") : (entry?.compat ?? "unrecognized");
    return {
      name: a.name,
      winget_id: a.winget_id,
      compat,
      install: target === "windows" ? (a.winget_id ? "winget" : null) : (entry?.install?.(target) ?? null),
      alternatives: target === "windows" ? [] : (entry?.alternatives ?? []),
      note: target === "windows" ? null : (entry?.note ?? (a.winget_id ? null : "not recognized; install it manually")),
      profiles: a.profile_templates.map((t) => previewProfile(t, target)),
    };
  });
  const count = (c: Compat) => out.filter((o) => o.compat === c).length;
  return { target, apps: out, summary: { exact_match: count("exact_match"), alternative_available: count("alternative_available"), os_exclusive: count("os_exclusive"), unrecognized: count("unrecognized") } };
}

function previewUnattend(r: UnattendRequest) {
  const files = [
    r.windows && { file: "autounattend.xml", family: "windows" as const, bytes: 4210 },
    r.ubuntu && { file: "autoinstall.yaml", family: "ubuntu" as const, bytes: 6120 },
    r.fedora && { file: "ks.cfg", family: "fedora" as const, bytes: 5310 },
  ].filter(Boolean) as { file: string; family: "windows" | "ubuntu" | "fedora"; bytes: number }[];
  return { files: files.map((f) => ({ ...f, interactive_partitioning: true, problems: [] })), all_interactive: true };
}

const BOOT = {
  available: true,
  reason: null,
  esp_uuid: "A1B2-C3D4",
  efi_dirs: [
    { name: "Boot", backed_up: false, note: "shared fallback loader; Windows recreates it" },
    { name: "Microsoft", backed_up: false, note: "Windows owns this folder; it is never read or written" },
    { name: "fedora", backed_up: true, note: null },
    { name: "ubuntu", backed_up: true, note: null },
  ],
  firmware_entries: ["Windows Boot Manager", "ubuntu", "Fedora"],
  microsoft_untouched: true,
};

// ---- Backup build ---------------------------------------------------------------------------------------------------

function plan(req: BackupRequest): BackupPlan {
  const drive = DRIVES.find((d) => d.root === req.target_root)!;
  const sources = [
    ...req.apps.map((a) => ({ kind: "app" as const, label: a.name, app_name: a.name, app_version: a.version, winget_id: null, config_path: null, path: `C:\\Users\\you\\AppData\\Roaming\\${a.name}`, excludes: [], size_bytes: 80 * MIB, file_count: 900 })),
    ...req.custom_paths.map((p) => ({ kind: "custom" as const, label: p.split("\\").pop() ?? p, app_name: null, app_version: null, winget_id: null, config_path: null, path: p, excludes: [], size_bytes: node(p, p.split("\\").pop() ?? p).size_bytes, file_count: 4000 })),
  ];
  const bytes = sources.reduce((n, s) => n + s.size_bytes, 0);
  const previous = drive.root === "E:\\" ? 3.1 * GIB : 0;
  const required = bytes + previous + 256 * MIB;
  const fat = /^fat(12|16|32)?$/i.test(drive.filesystem ?? "");
  const problems = drive.free_bytes < required ? [`Not enough free space on ${drive.root}: ${(required / GIB).toFixed(1)} GB needed, ${(drive.free_bytes / GIB).toFixed(1)} GB free`] : [];
  return {
    target_root: drive.root,
    backup_root: `${drive.root}PRE_RECOVERY`,
    sources,
    reinstall_only: [],
    required_bytes: required,
    free_bytes: drive.free_bytes,
    previous_bundle_bytes: previous,
    estimated_compressed_bytes: bytes * 0.6,
    filesystem: drive.filesystem,
    fat32_split: fat,
    problems,
    notes: fat ? [`${drive.root} is formatted as FAT32, which cannot hold files over 4 GB. Large backups are split into 2 GB parts (.part1, .part2, ...) automatically; no reformat is needed.`] : [],
  };
}

async function build(req: BackupRequest): Promise<BackupResult> {
  cancelled = false;
  const p = plan(req);
  const names = p.sources.map((s) => s.label);
  const total = p.sources.reduce((n, s) => n + s.size_bytes, 0);
  let done = 0;
  const base = { track: "build" as Track, detail: null, attempt: null, items_per_min: null, rescue: null };
  const started = performance.now();
  for (const [i, s] of p.sources.entries()) {
    for (let step = 1; step <= 6; step++) {
      if (cancelled) throw "backup cancelled";
      await sleep(200);
      done += s.size_bytes / 6;
      const secs = (performance.now() - started) / 1000;
      emit("build-telemetry", { ...base, stage: "compress", state: "progress", item: s.label, done: i, total: names.length, bytes_done: done, bytes_total: total, throughput_bps: done / secs, eta_secs: ((total - done) / (done / secs)) | 0 } as TelemetryEvent);
    }
  }
  const chunks = [...names.map((n) => `app_${n.toLowerCase().replace(/\W+/g, "_")}.bin`), "PRE.exe"];
  let verified = 0;
  const vstart = performance.now();
  for (const [i, c] of chunks.entries()) {
    if (cancelled) throw "backup cancelled";
    await sleep(350);
    verified += total / chunks.length;
    const secs = (performance.now() - vstart) / 1000;
    emit("build-telemetry", { ...base, stage: "verify_bundle", state: "progress", item: c, done: i + 1, total: chunks.length, bytes_done: verified, bytes_total: total, throughput_bps: verified / secs, eta_secs: ((total - verified) / (verified / secs)) | 0 } as TelemetryEvent);
  }
  return {
    backup_dir: `${req.target_root}PRE_RECOVERY`,
    manifest_path: `${req.target_root}PRE_RECOVERY\\manifest.json`,
    blob_count: names.length,
    file_count: 31842,
    original_bytes: total,
    compressed_bytes: p.estimated_compressed_bytes * 0.93,
    skipped_files: [{ path: "C:\\Users\\you\\AppData\\Roaming\\Code\\User\\globalStorage\\state.vscdb-wal", reason: "locked by another program" }],
    agent_path: `${req.target_root}PRE_RECOVERY\\PRE.exe`,
    warnings: req.boot_guard ? [] : ["Boot files were not backed up: the option was off."],
    boot_guard_loaders: req.boot_guard ? ["fedora", "ubuntu"] : null,
    unattend_files: req.unattend ? [`${req.target_root}PRE_RECOVERY\\unattend\\autounattend.xml`, `${req.target_root}autounattend.xml`] : [],
  };
}

// ---- Restore simulation -----------------------------------------------------------------------------------------

const ev = (track: Track, stage: Stage, state: ItemState, item: string | null, extra: Partial<TelemetryEvent> = {}): TelemetryEvent => ({
  track, stage, state, item, detail: null, attempt: null, done: 0, total: 0, bytes_done: 0, bytes_total: 0, throughput_bps: null, items_per_min: null, eta_secs: null, rescue: null, ...extra,
});

const SCRIPT = `#!/bin/sh
# Generated by PRE. Run on the Linux system as root: sudo sh fix_fstab_uuid.sh
# The EFI partition's ID changed from ABCD-1234 to 1111-FFFF.
set -e
cp /etc/fstab /etc/fstab.pre-pre.bak
sed -i -E '/[[:space:]]\\/boot\\/efi[[:space:]]/ s/UUID="?ABCD-1234"?/UUID=1111-FFFF/I' /etc/fstab
echo "Updated the EFI partition line in /etc/fstab (backup: /etc/fstab.pre-pre.bak)"
`;

async function restore(dry: boolean): Promise<PipelineReport> {
  cancelled = false;
  skipped.clear();
  retried.clear();
  const check = () => {
    if (cancelled) throw "backup cancelled";
  };
  emit("restore-telemetry", ev("gate", "verify", "started", "blake3 verification of every chunk", { total: 6 }));
  await sleep(900);
  if (scenario === "damaged") {
    emit("restore-telemetry", ev("gate", "verify", "failed", null, { detail: "app_ssh.bin: blake3 mismatch; the file is corrupted" }));
    throw "Restore aborted, nothing was written or installed:\ndamaged chunk: app_ssh.bin: blake3 mismatch; the file is corrupted";
  }
  emit("restore-telemetry", ev("gate", "verify", "done", null, { done: 6, total: 6, detail: "every chunk matches" }));

  const files = ["Visual Studio Code", "Git", "SSH keys", String.raw`C:\Users\you\Documents\thesis`];
  const packages = ["Visual Studio Code (Winget Microsoft.VisualStudioCode)", "Git (Winget Git.Git)", "7-Zip (Winget 7zip.7zip)", "VLC media player (Winget VideoLAN.VLC)"];
  const exts = ["ms-python.python", "rust-lang.rust-analyzer"];
  const tag = (list: string[], track: Track, stage: Stage, state: ItemState) => list.forEach((l) => emit("restore-telemetry", ev(track, stage, state, l)));

  if (!dry) tag(files, "a", "files", "planned");
  for (const [i, f] of files.entries()) {
    check();
    emit("restore-telemetry", ev("a", "files", dry ? "planned" : "started", f, { done: i, total: files.length, bytes_total: 600 * MIB }));
    for (let s = 1; s <= (dry ? 0 : 4); s++) {
      await sleep(250);
      emit("restore-telemetry", ev("a", "files", "progress", f, { done: i, total: files.length, bytes_done: (i * 4 + s) * 38 * MIB, bytes_total: 600 * MIB, throughput_bps: 52 * MIB, eta_secs: 20 - i * 5 }));
    }
    emit("restore-telemetry", ev("a", "files", dry ? "planned" : "done", f, { done: i + 1, total: files.length, detail: f === "SSH keys" ? "2 written, 1 left behind (PuTTY key)" : "restored" }));
  }
  emit("restore-telemetry", ev("a", "registry", dry ? "planned" : "done", String.raw`HKCU\Software\7-Zip`, { done: 1, total: 1, detail: "12 value(s) " + (dry ? "would be written" : "written") }));
  emit("restore-telemetry", ev("a", "boot_guard", dry ? "planned" : "done", "dual-boot recovery", {
    done: 1,
    total: 1,
    detail: "1 warning(s)",
    rescue: scenario === "uuid" ? { old_uuid: "ABCD-1234", new_uuid: "1111-FFFF", script_path: String.raw`E:\PRE_RECOVERY\boot_guard\fix_fstab_uuid.sh` } : null,
  }));

  if (dry) {
    tag(packages, "b", "packages", "planned");
    tag(exts, "b", "extensions", "planned");
  } else {
    tag(packages, "b", "packages", "planned");
    tag(exts, "b", "extensions", "planned");
    emit("restore-telemetry", ev("b", "wait_network", "started", "network", { total: 6, detail: "waiting for connectivity before installing" }));
    const polls = scenario === "offline" ? 40 : 4;
    for (let i = 0; i < polls; i++) {
      check();
      emit("restore-telemetry", ev("b", "wait_network", "waiting", "network", { detail: "offline; checking again in 3s" }));
      await sleep(1500);
    }
    emit("restore-telemetry", ev("b", "wait_network", "done", "network", { detail: "online" }));
    for (const [i, p] of packages.entries()) {
      check();
      if (skipped.has(p)) {
        emit("restore-telemetry", ev("b", "packages", "skipped", p, { done: i + 1, total: 6, detail: "skipped by you" }));
        continue;
      }
      emit("restore-telemetry", ev("b", "packages", "started", p, { done: i, total: 6 }));
      await sleep(900);
      if (p.startsWith("7-Zip")) {
        for (const attempt of [2, 3]) {
          emit("restore-telemetry", ev("b", "packages", "retrying", p, { detail: "Installer failed with exit code: 1603", attempt: [attempt, 3], done: i, total: 6 }));
          for (let w = 0; w < 8 && !skipped.has(p) && !retried.has(p); w++) await sleep(500);
          retried.delete(p);
          if (skipped.has(p)) break;
          await sleep(500);
        }
        if (skipped.has(p)) {
          emit("restore-telemetry", ev("b", "packages", "skipped", p, { done: i + 1, total: 6, detail: "skipped by you after 2 attempt(s): Installer failed with exit code: 1603" }));
          continue;
        }
      }
      emit("restore-telemetry", ev("b", "packages", "done", p, { done: i + 1, total: 6, items_per_min: 6.5, eta_secs: (5 - i) * 9, detail: "Successfully installed" }));
    }
    for (const [i, x] of exts.entries()) {
      check();
      emit("restore-telemetry", ev("b", "extensions", "started", x, { done: 4 + i, total: 6 }));
      await sleep(800);
      emit("restore-telemetry", ev("b", "extensions", skipped.has(x) ? "skipped" : "done", x, { done: 5 + i, total: 6 }));
    }
  }
  emit("restore-telemetry", ev("b", "finished", "done", null, { detail: "finished" }));
  const done = (label: string, status: "done" | "planned" = dry ? "planned" : "done") => ({ label, status, detail: "", attempts: dry ? 0 : 1 });
  return {
    dry_run: dry,
    source_os: "windows",
    target_os: "windows",
    gate: { chunks_verified: 6, bytes_verified: 640 * MIB, boot_files_verified: 6, legacy_unchecked: false },
    files: files.map((f) => ({ label: f, target: f, status: dry ? "planned" : "done", files_written: 120, files_kept: 0, files_filtered: f === "SSH keys" ? 1 : 0, detail: "", skipped: [] })),
    registry: [done(String.raw`HKCU\Software\7-Zip`)],
    boot: { result: "recovered" },
    packages: packages.map((p) => done(p)),
    extensions: exts.map((x) => done(x)),
    manual: dry ? [] : [{ name: "Obscure Tool", hint: "Choco obscure-tool", reason: "winget: not found; scoop: not found; chocolatey: Chocolatey is not installed on this system" }],
    warnings: [],
  };
}

// ---- Command table ----------------------------------------------------------------------------------------------------

type Handler = (args: Record<string, unknown>) => unknown;
const commands: Record<string, Handler> = {
  get_agent_info: () => ({ version: "preview", os: "windows", arch: "x86_64" }),
  get_launch_info: () => ({ auto_restore: q.has("autorestore"), dry_run: q.has("dry"), bundle: q.has("autorestore") ? String.raw`E:\PRE_RECOVERY` : null, target_user: null, os: "windows" }),
  get_risk_thresholds: () => ({ large_dir_bytes: GIB, large_dir_files: 5000 }),
  scan_installed_apps: async () => {
    await sleep(500);
    return APPS;
  },
  analyze_directory: async (a) => {
    await sleep(120);
    const path = String(a.path);
    return node(path, path.split("\\").filter(Boolean).pop() ?? path);
  },
  list_user_folders: () => ["Documents", "Pictures", "Desktop", "Downloads"].map((l) => ({ key: l.toLowerCase(), label: l, path: `C:\\Users\\you\\${l}`, exists: true })),
  list_drives: () => DRIVES,
  plan_backup: async (a) => {
    await sleep(300);
    return plan(a.request as BackupRequest);
  },
  start_backup: (a) => build(a.request as BackupRequest),
  cancel_job: () => void (cancelled = true),
  preview_migration: (a) => previewMigration(a.target as TargetKind, a.apps as PreviewApp[]),
  preview_boot_guard: async () => {
    await sleep(600);
    return BOOT;
  },
  preview_unattend: (a) => previewUnattend(a.request as UnattendRequest),
  detect_backups: () => ({
    launch_backup: q.has("autorestore") ? String.raw`E:\PRE_RECOVERY` : null,
    backups: [{ backup_dir: String.raw`E:\PRE_RECOVERY`, created_at: "2026-11-28T10:14:03Z", app_count: 9, data_count: 2, original_bytes: 3.4 * GIB, compressed_bytes: 1.9 * GIB, error: null }],
  }),
  start_auto_restore: (a) => restore(Boolean((a.request as { dry_run: boolean }).dry_run)),
  control_item: (a) => {
    (a.action === "skip" ? skipped : retried).add(String(a.label));
  },
  read_rescue_script: () => SCRIPT,
  get_agent_config: () => agentConfig,
  save_agent_config: (a) => (agentConfig = { ...(a.input as typeof agentConfig), api_key: (a.input as typeof agentConfig).api_key ? "••••••••" : null }),
  test_agent_connection: async () => {
    await sleep(400);
    return { ok: true, message: "Connected. 2 model(s) available; choose one.", models: ["qwen2.5:7b", "llama3.1:8b"], model_found: null };
  },
  agent_suggest_backup: async () => {
    await sleep(1200);
    return {
      include: [
        { kind: "app", name: APPS[0].name, reason: "Its settings are worth keeping." },
        { kind: "folder", name: String.raw`C:\Users\you\Documents`, reason: "Your own documents." },
      ],
      exclude: [{ kind: "folder", name: String.raw`C:\Users\you\Downloads\node_modules`, reason: "Can be downloaded again." }],
      summary: "Keep your settings and documents; skip caches.",
      steps: 4,
      truncated: false,
    };
  },
  agent_diagnose: async () => {
    await sleep(1200);
    return {
      fixes: [{ item: "Obscure Tool", action: "use_manager", manager: "scoop", url: null, silent_args: null, steps: null, reason: "winget has no package; Scoop's extras bucket may." }],
      unaddressed: [],
      summary: "One fix proposed.",
      steps: 3,
      truncated: false,
    };
  },
};
let agentConfig = { base_url: "http://127.0.0.1:11434/v1", model: "", api_key: null as string | null, timeout_secs: 60, allow_remote: false };

export async function invoke<T>(cmd: string, args: Record<string, unknown>): Promise<T> {
  const handler = commands[cmd];
  if (!handler) throw `preview mode has no sample data for ${cmd}`;
  return (await handler(args)) as T;
}
