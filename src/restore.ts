// Restore tab: detect backups (incl. post-format launch), verify every blob, review overwrites,
// then dry-run or restore (winget installs + profile/data extraction).
import { $, el, formatBytes, formatCount, riskBadge } from "./dom";
import { cancelJob, detectBackups, onRestoreProgress, startRestore, verifyRestore } from "./ipc";
import type { BackupSummary, InstallStatus, RestorePlan, RestoreProgress, RestoreReport, RestoreRequest } from "./types";

let backups: BackupSummary[] = [];
let selectedDir: string | null = null;
let plan: RestorePlan | null = null;
/** Request (minus dry_run) the plan was verified for; any option change makes it stale. */
let planKey = "";
let overwriteAck = false;
let running = false;

const INSTALL_LABELS: Record<InstallStatus, [string, string]> = {
  installed: ["Installed", "text-emerald-300"],
  already_installed: ["Already installed", "text-slate-300"],
  reboot_required: ["Installed, reboot required", "text-amber-300"],
  not_found: ["Not found in winget", "text-red-300"],
  failed: ["Failed", "text-red-300"],
  planned: ["Will install", "text-sky-300"],
  skipped: ["Skipped", "text-slate-500"],
};

function currentRequest(dryRun: boolean): RestoreRequest | null {
  if (!selectedDir) return null;
  const sandbox = $<HTMLInputElement>("#opt-sandbox").value.trim();
  return {
    backup_dir: selectedDir,
    install_apps: $<HTMLInputElement>("#opt-install").checked,
    overwrite_existing: $<HTMLInputElement>("#opt-overwrite").checked,
    dry_run: dryRun,
    sandbox_root: sandbox || null,
  };
}

const keyOf = (r: RestoreRequest | null) => JSON.stringify(r && { ...r, dry_run: false });
const existingTotal = () => plan?.items.reduce((n, i) => n + i.existing_files, 0) ?? 0;
const needsAck = () => $<HTMLInputElement>("#opt-overwrite").checked && existingTotal() > 0;

export async function initRestore(selectTab: (name: string) => void) {
  $("#restore-path-form").addEventListener("submit", (e) => {
    e.preventDefault();
    const path = $<HTMLInputElement>("#restore-path").value.trim();
    if (path) choose(path);
  });
  $("#verify-restore").addEventListener("click", () => void verify());
  $("#dry-run").addEventListener("click", () => void run(true));
  $("#start-restore").addEventListener("click", () => void run(false));
  $("#cancel-restore").addEventListener("click", () => void cancelJob());
  $("#overwrite-ack").addEventListener("change", (e) => {
    overwriteAck = (e.target as HTMLInputElement).checked;
    update();
  });
  for (const id of ["#opt-install", "#opt-overwrite", "#opt-sandbox"]) {
    $(id).addEventListener("input", update);
  }
  $("#restore-banner-open").addEventListener("click", () => selectTab("restore"));
  await onRestoreProgress(showProgress);

  const detected = await detectBackups();
  backups = detected.backups;
  selectedDir = detected.launch_backup ?? backups.find((b) => !b.error)?.backup_dir ?? null;
  renderBackups();
  update();

  if (backups.length) {
    const newest = backups.find((b) => b.backup_dir === selectedDir) ?? backups[0];
    $("#restore-banner-text").textContent =
      `Backup from ${formatDate(newest.created_at)} found at ${newest.backup_dir}.`;
    $("#restore-banner").classList.remove("hidden");
  }
  // Launched from a backup drive after the format: go straight to restoring.
  if (detected.launch_backup) selectTab("restore");
}

function choose(dir: string) {
  selectedDir = dir;
  renderBackups();
  update();
}

function formatDate(iso: string | null): string {
  if (!iso) return "unknown date";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
}

function renderBackups() {
  const list = $("#restore-backups");
  if (!backups.length) {
    list.replaceChildren(el("li", "px-4 py-3 text-sm text-slate-400", "No backups found on local drives. Enter a backup folder below."));
    return;
  }
  list.replaceChildren(
    ...backups.map((b) => {
      const label = el("label", `flex items-center gap-3 px-4 py-3 text-sm ${b.error ? "opacity-60" : "cursor-pointer"}`);
      const radio = el("input", "accent-sky-500");
      radio.type = "radio";
      radio.name = "restore-backup";
      radio.checked = b.backup_dir === selectedDir;
      radio.disabled = b.error !== null;
      radio.addEventListener("change", () => choose(b.backup_dir));
      const body = el("div", "min-w-0 flex-1");
      body.append(
        el("div", "font-medium", formatDate(b.created_at)),
        el("div", "truncate font-mono text-xs text-slate-400", b.backup_dir),
      );
      const meta = b.error
        ? el("span", "text-xs text-red-300", b.error)
        : el("span", "shrink-0 text-xs text-slate-400",
            `${b.app_count} app entries · ${b.data_count} folders · ${formatBytes(b.original_bytes)} (${formatBytes(b.compressed_bytes)} packed)`);
      label.append(radio, body, meta);
      const li = el("li");
      li.append(label);
      return li;
    }),
  );
}

async function verify() {
  const req = currentRequest(false);
  if (!req) {
    $("#restore-status").textContent = "Choose a backup first.";
    return;
  }
  running = true;
  overwriteAck = false;
  update();
  $("#restore-status").textContent = "Verifying every blob (checksums, paths, file counts)…";
  $("#restore-progress").classList.remove("hidden");
  $("#cancel-restore").classList.remove("hidden");
  $("#restore-result").replaceChildren();
  try {
    plan = await verifyRestore(req);
    planKey = keyOf(req);
    $("#restore-status").textContent = "";
    renderPlan(plan);
  } catch (err) {
    plan = null;
    $("#restore-status").textContent = `Verification failed: ${err}`;
  } finally {
    running = false;
    $("#cancel-restore").classList.add("hidden");
    update();
  }
}

function renderPlan(p: RestorePlan) {
  const parts: HTMLElement[] = [];
  if (p.problems.length) {
    const box = el("ul", "space-y-1 rounded border border-red-500/60 bg-red-500/10 px-4 py-3 text-sm text-red-300");
    box.append(el("li", "font-medium", "Restore is blocked. Nothing will be changed until these are resolved:"));
    p.problems.forEach((m) => box.append(el("li", "", `✖ ${m}`)));
    parts.push(box);
  } else {
    parts.push(el("p", "text-sm text-emerald-300", `✔ All ${p.items.length} blob(s) verified (checksums, paths and file counts match).`));
  }

  const items = el("ul", "divide-y divide-slate-800 rounded border border-slate-800");
  for (const i of p.items) {
    const li = el("li", "flex items-center gap-3 px-4 py-2 text-sm");
    li.append(el("span", i.verified ? "text-emerald-400" : "text-red-400", i.verified ? "✔" : "✖"));
    const body = el("div", "min-w-0 flex-1");
    body.append(
      el("div", "truncate", i.label),
      el("div", "truncate font-mono text-xs text-slate-500", i.target_path ? `→ ${i.target_path}` : i.problem ?? ""),
    );
    const split = i.parts.length > 1 ? ` · ${i.parts.length} parts` : "";
    li.append(body, el("span", "shrink-0 text-xs text-slate-400", `${formatBytes(i.original_bytes)} · ${formatCount(i.file_count)} files${split}`));
    if (i.existing_files > 0) li.append(riskBadge(`${formatCount(i.existing_files)} existing`));
    items.append(li);
  }
  parts.push(items);

  if (p.installs.length) {
    const winget = p.winget_version ? `winget ${p.winget_version}` : "winget not checked (install apps is off)";
    parts.push(el("p", "text-xs text-slate-400",
      `${p.installs.length} app(s) to install, once each (${winget}): ${p.installs.map((i) => i.id).join(", ")}`));
  }
  if (p.manual_apps.length) {
    parts.push(el("p", "text-xs text-slate-400", `Reinstall manually (not in winget rules): ${p.manual_apps.join(", ")}`));
  }
  $("#restore-plan").replaceChildren(...parts);
}

function update() {
  const stale = !plan || planKey !== keyOf(currentRequest(false));
  const existing = existingTotal();
  const overwrite = $<HTMLInputElement>("#opt-overwrite").checked;

  const review = $("#overwrite-review");
  review.classList.toggle("hidden", stale || existing === 0);
  $("#overwrite-review-text").textContent = overwrite
    ? `${formatCount(existing)} file(s) already exist at the restore locations and will be REPLACED by the backed-up versions.`
    : `${formatCount(existing)} file(s) already exist at the restore locations and will be kept (their backed-up versions are skipped).`;
  $("#overwrite-ack-row").classList.toggle("hidden", !overwrite);
  $<HTMLInputElement>("#overwrite-ack").checked = overwriteAck;

  const valid = !running && !stale && plan !== null && plan.problems.length === 0;
  $<HTMLButtonElement>("#verify-restore").disabled = running || !selectedDir;
  $<HTMLButtonElement>("#dry-run").disabled = !valid;
  $<HTMLButtonElement>("#start-restore").disabled = !valid || (needsAck() && !overwriteAck);

  let hint = "";
  if (running) hint = "Working…";
  else if (!selectedDir) hint = "Choose a backup.";
  else if (stale) hint = plan ? "Backup or options changed: verify again." : "Verify the backup to continue.";
  else if (plan?.problems.length) hint = "Resolve the problems above.";
  else if (needsAck() && !overwriteAck) hint = "Confirm the overwrite above to restore.";
  $("#restore-hint").textContent = hint;
}

async function run(dryRun: boolean) {
  const req = currentRequest(dryRun);
  if (!req) return;
  running = true;
  update();
  $("#restore-progress").classList.remove("hidden");
  $("#cancel-restore").classList.remove("hidden");
  $("#restore-result").replaceChildren();
  try {
    renderReport(await startRestore(req));
  } catch (err) {
    $("#restore-result").replaceChildren(
      el("div", "whitespace-pre-line rounded border border-red-500/60 bg-red-500/10 px-4 py-3 text-sm text-red-300", `Restore failed: ${err}`),
    );
  } finally {
    running = false;
    $("#cancel-restore").classList.add("hidden");
    if (!dryRun) plan = null; // targets changed; verify again before another run
    update();
  }
}

function showProgress(p: RestoreProgress) {
  const pct = p.bytes_total ? Math.min(100, (p.bytes_done / p.bytes_total) * 100) : 0;
  $("#restore-progress-fill").style.width = `${pct.toFixed(1)}%`;
  const verb = { verifying: "Verifying", installing: "Installing", extracting: "Restoring" }[p.phase];
  $("#restore-progress-text").textContent =
    `${verb} ${p.label} (${p.step + 1}/${p.total_steps}) · ${formatBytes(p.bytes_done)} / ${formatBytes(p.bytes_total)}`;
}

function renderReport(r: RestoreReport) {
  const failed = r.items.some((i) => i.status === "failed") || r.installs.some((i) => i.status === "failed" || i.status === "not_found");
  const tone = r.dry_run ? "border-sky-500/50 bg-sky-500/10" : failed ? "border-amber-500/50 bg-amber-500/10" : "border-emerald-500/50 bg-emerald-500/10";
  const box = el("div", `space-y-3 rounded border px-4 py-3 text-sm ${tone}`);
  box.append(el("div", "font-medium",
    r.dry_run ? "Dry run complete. Nothing was changed." : failed ? "⚠ Restore finished with issues" : "✔ Restore complete"));

  if (r.installs.length) {
    const list = el("ul", "space-y-1");
    for (const i of r.installs) {
      const [label, color] = INSTALL_LABELS[i.status];
      const li = el("li", "flex gap-3 text-xs");
      li.append(el("span", `w-44 shrink-0 ${color}`, label), el("span", "shrink-0 font-mono", i.id), el("span", "truncate text-slate-400", i.detail));
      list.append(li);
    }
    box.append(el("div", "text-xs font-semibold text-slate-300", "Apps"), list);
  }

  const items = el("ul", "space-y-1");
  for (const i of r.items) {
    const color = i.status === "failed" ? "text-red-300" : i.status === "planned" ? "text-sky-300" : "text-emerald-300";
    const li = el("li", "text-xs");
    const head = el("div", "flex gap-3");
    head.append(
      el("span", `w-20 shrink-0 ${color}`, i.status),
      el("span", "truncate font-mono", i.target_path),
      el("span", "shrink-0 text-slate-400", `${formatCount(i.files_written)} written${i.files_kept ? `, ${formatCount(i.files_kept)} kept` : ""}`),
    );
    li.append(head);
    if (i.detail) li.append(el("div", "pl-24 text-slate-400", i.detail));
    items.append(li);
  }
  box.append(el("div", "text-xs font-semibold text-slate-300", "Files"), items);

  if (r.manual_apps.length) {
    box.append(el("div", "text-xs text-slate-300", `Reinstall manually: ${r.manual_apps.join(", ")}`));
  }
  if (r.installs.some((i) => i.status === "reboot_required")) {
    box.append(el("div", "text-xs text-amber-300", "Some apps need a reboot to finish installing."));
  }
  $("#restore-result").replaceChildren(box);
}
