// Backup tab: destination drive, plan review (space + validation), failsafe acknowledgement,
// packaging progress and result.
import { selectedApps } from "./apps";
import { $, el, formatBytes, formatCount, riskBadge } from "./dom";
import { cancelJob, listDrives, onBackupProgress, planBackup, startBackup } from "./ipc";
import { selectedPaths, unselectedRisks } from "./storage";
import type { BackupPlan, BackupProgress, BackupRequest, BackupResult, DriveInfo } from "./types";

let drives: DriveInfo[] = [];
let target: string | null = null;
let plan: BackupPlan | null = null;
/** The request `plan` was built for; any selection change makes the plan stale. */
let planKey = "";
/** Risk list the user explicitly acknowledged leaving out. */
let ackKey = "";
let running = false;

function currentRequest(): BackupRequest | null {
  if (!target) return null;
  return { target_root: target, apps: selectedApps(), custom_paths: selectedPaths() };
}

const riskKey = () => JSON.stringify(unselectedRisks().map((r) => r.path));
const isStale = () => !plan || planKey !== JSON.stringify(currentRequest());

export async function initBackup() {
  $("#refresh-drives").addEventListener("click", () => void loadDrives());
  $("#review-plan").addEventListener("click", () => void review());
  $("#start-backup").addEventListener("click", () => void start());
  $("#cancel-backup").addEventListener("click", () => void cancelJob());
  $<HTMLInputElement>("#risk-ack").addEventListener("change", (e) => {
    ackKey = (e.target as HTMLInputElement).checked ? riskKey() : "";
    updateStart();
  });
  await onBackupProgress(showProgress);
  await loadDrives();
}

/** Called whenever the tab is shown, since selections live in the other tabs. */
export function refreshBackup() {
  const apps = selectedApps().length;
  const folders = selectedPaths().length;
  $("#selection-summary").textContent = `${apps} app(s) and ${folders} folder(s) selected.`;
  renderRisks();
  updateStart();
}

async function loadDrives() {
  drives = await listDrives();
  if (target && !drives.some((d) => d.root === target && !d.is_system)) target = null;
  renderDrives();
  updateStart();
}

function renderDrives() {
  const rows = drives.map((d) => {
    const label = el("label", "flex items-center gap-3 px-4 py-3 text-sm");
    label.classList.add(d.is_system ? "opacity-50" : "cursor-pointer");
    const radio = el("input", "accent-sky-500");
    radio.type = "radio";
    radio.name = "target-drive";
    radio.checked = d.root === target;
    radio.disabled = d.is_system;
    radio.addEventListener("change", () => {
      target = d.root;
      updateStart();
    });

    const name = el("div", "flex-1");
    name.append(el("div", "font-medium", `${d.root} ${d.label}`.trim()));
    const detail = d.is_system
      ? "Windows system drive: erased on reinstall, cannot be used"
      : d.kind === "removable"
        ? "External / removable drive"
        : d.kind === "network"
          ? "Network drive"
          : "Fixed drive";
    name.append(el("div", "text-xs text-slate-400", detail));

    const used = d.total_bytes ? 1 - d.free_bytes / d.total_bytes : 0;
    const bar = el("div", "h-1.5 w-32 overflow-hidden rounded bg-slate-800");
    const fill = el("div", "h-full bg-sky-600");
    fill.style.width = `${Math.round(used * 100)}%`;
    bar.append(fill);
    const space = el("div", "text-right text-xs text-slate-400");
    space.append(el("div", "", `${formatBytes(d.free_bytes)} free of ${formatBytes(d.total_bytes)}`), bar);

    label.append(radio, name, space);
    const li = el("li");
    li.append(label);
    return li;
  });
  $("#drive-list").replaceChildren(...rows);
}

async function review() {
  const req = currentRequest();
  const status = $("#plan-status");
  if (!req) {
    status.textContent = "Choose a destination drive first.";
    return;
  }
  status.textContent = "Measuring selected data and checking the destination…";
  $<HTMLButtonElement>("#review-plan").disabled = true;
  try {
    plan = await planBackup(req);
    planKey = JSON.stringify(req);
    status.textContent = "";
    renderPlan(plan);
  } catch (err) {
    status.textContent = `Review failed: ${err}`;
  } finally {
    $<HTMLButtonElement>("#review-plan").disabled = false;
    updateStart();
  }
}

function renderPlan(p: BackupPlan) {
  const box = $("#plan");
  const parts: HTMLElement[] = [];

  const ok = p.free_bytes >= p.required_bytes;
  const space = el("div", `rounded border px-4 py-3 text-sm ${ok ? "border-slate-700" : "border-red-500/60 bg-red-500/10"}`);
  space.append(
    el("div", "", `Destination: ${p.backup_root}\\<timestamp>`),
    el("div", ok ? "text-slate-300" : "text-red-300",
      `Space needed (uncompressed, with margin): ${formatBytes(p.required_bytes)} · free: ${formatBytes(p.free_bytes)}`),
  );
  parts.push(space);

  if (p.problems.length) {
    const problems = el("ul", "space-y-1 rounded border border-red-500/60 bg-red-500/10 px-4 py-3 text-sm text-red-300");
    p.problems.forEach((msg) => problems.append(el("li", "", `✖ ${msg}`)));
    parts.push(problems);
  }

  const table = el("ul", "divide-y divide-slate-800 rounded border border-slate-800");
  for (const s of p.sources) {
    const li = el("li", "flex items-baseline justify-between gap-4 px-4 py-2 text-sm");
    const left = el("div", "min-w-0");
    left.append(
      el("div", "truncate", s.kind === "app" ? `${s.label}` : s.path),
      el("div", "truncate font-mono text-xs text-slate-500", s.kind === "app" ? (s.config_path ?? s.path) : "user data"),
    );
    li.append(left, el("span", "shrink-0 text-xs text-slate-400", `${formatBytes(s.size_bytes)} · ${formatCount(s.file_count)} files`));
    table.append(li);
  }
  if (p.sources.length) parts.push(table);

  if (p.reinstall_only.length) {
    parts.push(el("p", "text-xs text-slate-400",
      `Reinstall only (no profile data): ${p.reinstall_only.map((a) => a.name).join(", ")}`));
  }
  if (p.notes.length) {
    const notes = el("details", "text-xs text-slate-400");
    notes.append(el("summary", "cursor-pointer", `${p.notes.length} note(s)`));
    p.notes.forEach((n) => notes.append(el("div", "pl-4", n)));
    parts.push(notes);
  }
  box.replaceChildren(...parts);
}

function renderRisks() {
  const risks = unselectedRisks();
  const panel = $("#risk-review");
  const list = $("#risk-review-list");
  panel.classList.toggle("hidden", risks.length === 0);
  list.replaceChildren(
    ...risks.map((r) => {
      const li = el("li", "flex items-center justify-between gap-4 text-xs");
      li.append(el("span", "truncate font-mono", r.path), riskBadge(`${formatBytes(r.bytes)} · ${formatCount(r.files)} files`));
      return li;
    }),
  );
  $<HTMLInputElement>("#risk-ack").checked = risks.length > 0 && ackKey === riskKey();
}

function updateStart() {
  const risks = unselectedRisks();
  const acknowledged = risks.length === 0 || ackKey === riskKey();
  const stale = isStale();
  const ready = !running && !stale && plan !== null && plan.problems.length === 0 && acknowledged;
  $<HTMLButtonElement>("#start-backup").disabled = !ready;

  let hint = "";
  if (running) hint = "Backup in progress…";
  else if (!target) hint = "Choose a destination drive.";
  else if (stale) hint = plan ? "Selection or destination changed: review the plan again." : "Review the plan to continue.";
  else if (plan?.problems.length) hint = "Resolve the problems above to continue.";
  else if (!acknowledged) hint = "Confirm the unselected folders above to continue.";
  $("#start-hint").textContent = hint;
}

async function start() {
  const req = currentRequest();
  if (!req) return;
  running = true;
  updateStart();
  $("#progress").classList.remove("hidden");
  $("#cancel-backup").classList.remove("hidden");
  $("#result").replaceChildren();
  try {
    renderResult(await startBackup(req));
  } catch (err) {
    $("#result").replaceChildren(el("div", "rounded border border-red-500/60 bg-red-500/10 px-4 py-3 text-sm text-red-300", `Backup failed: ${err}`));
  } finally {
    running = false;
    $("#cancel-backup").classList.add("hidden");
    plan = null; // free space changed; require a fresh review for another run
    updateStart();
    void loadDrives();
  }
}

function showProgress(p: BackupProgress) {
  const pct = p.bytes_total ? Math.min(100, (p.bytes_done / p.bytes_total) * 100) : 100;
  $("#progress-fill").style.width = `${pct.toFixed(1)}%`;
  $("#progress-text").textContent =
    p.phase === "finalizing"
      ? "Writing backup_manifest.json…"
      : `Compressing ${p.source_label} (${p.source_index + 1}/${p.source_count}) · ${formatBytes(p.bytes_done)} / ${formatBytes(p.bytes_total)} · ${formatCount(p.files_done)} files`;
}

function renderResult(r: BackupResult) {
  const ratio = r.original_bytes ? (r.compressed_bytes / r.original_bytes) * 100 : 0;
  const box = el("div", "space-y-2 rounded border border-emerald-500/50 bg-emerald-500/10 px-4 py-3 text-sm");
  box.append(
    el("div", "font-medium text-emerald-300", "✔ Backup complete"),
    el("div", "font-mono text-xs", r.manifest_path),
    el("div", "text-xs text-slate-300",
      `${r.blob_count} blob(s) · ${formatCount(r.file_count)} files · ${formatBytes(r.original_bytes)} → ${formatBytes(r.compressed_bytes)} (${ratio.toFixed(0)}%)`),
  );
  if (r.agent_path) {
    box.append(el("div", "text-xs text-slate-300",
      `After reinstalling Windows, run ${r.agent_path} to restore. It finds this backup automatically.`));
  }
  if (r.skipped_files.length) {
    const details = el("details", "text-xs text-amber-300");
    details.append(
      el("summary", "cursor-pointer",
        `⚠ ${formatCount(r.skipped_files.length)} file(s) could not be read fully (usually locked by a running app). Close the app and run again to include them.`),
    );
    for (const f of r.skipped_files.slice(0, 200)) {
      details.append(el("div", "truncate pl-4 font-mono text-slate-400", `${f.path}: ${f.reason}`));
    }
    box.append(details);
  }
  $("#result").replaceChildren(box);
}
