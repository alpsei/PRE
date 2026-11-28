// Step 3: pick the USB drive, read the pre-flight summary, build and verify the bundle.
import { button, debounce, el, formatBytes, formatCount, formatEta, formatRate, isFatFamily, pill } from "./dom";
import { cancelJob, listDrives, onBuildTelemetry, planBackup, previewMode, startBackup } from "./ipc";
import { selectedApps } from "./apps";
import type { GaugeModel } from "./gauge";
import { state, STEP, unattendRequest } from "./state";
import { selectedPaths, unselectedRisks } from "./storage";
import type { BackupPlan, BackupRequest, BackupResult, DriveInfo, TelemetryEvent } from "./types";
import type { Ctx, Step } from "./wizard";

export function createStep3(ctx: Ctx): Step {
  const page = el("section", "page");
  const head = el("header", "page-head");
  head.append(
    el("h1", "", "Build the recovery bundle"),
    el("p", "lead", "The bundle is one folder, PRE_RECOVERY, with the program, your data and a checksum for every piece. Put it on a drive that survives the reinstall."),
  );

  // ---- Drive -------------------------------------------------------------------------------------
  const driveBox = el("section", "section");
  const driveHead = el("div", "field-row");
  driveHead.style.alignItems = "baseline";
  const driveTitle = el("h2", "", "Destination drive");
  driveTitle.style.flex = "1";
  driveHead.append(driveTitle, button("Refresh", "btn btn-quiet", () => void loadDrives()));
  const driveError = el("p", "small");
  driveError.style.color = "var(--damaged)";
  const driveList = el("ul", "rows");
  driveBox.append(driveHead, el("p", "hint", "A clean install can delete every partition of the system disk, so the Windows drive is not offered. An external drive is the safest choice."), driveError, driveList);

  // ---- Pre-flight ---------------------------------------------------------------------------------
  const preflight = el("section", "section");
  const preflightBody = el("div");
  preflight.append(el("h2", "", "Pre-flight summary"), preflightBody);

  // ---- Build / progress / result -----------------------------------------------------------------------
  const risk = el("div");
  const ackBox = el("input");
  ackBox.type = "checkbox";
  ackBox.style.accentColor = "var(--ink)";
  const buildBtn = button("Build recovery bundle", "btn btn-primary", () => void build());
  const cancelBtn = button("Cancel", "btn btn-danger", () => void cancelJob());
  cancelBtn.hidden = true;
  const hint = el("span", "hint small");
  const buildRow = el("div", "footer-actions");
  buildRow.append(button("Back", "btn", () => ctx.go(STEP.safety)), el("span", "spacer"), hint, cancelBtn, buildBtn);
  const progress = el("div", "meter");
  progress.hidden = true;
  const resultBox = el("div");
  page.append(head, driveBox, preflight, risk, progress, resultBox, buildRow);

  let drives: DriveInfo[] = [];
  let building = false;
  let lastPlan: BackupPlan | null = null;
  let ack = false;

  const request = (): BackupRequest => ({
    target_root: state.drive!.root,
    apps: selectedApps(),
    custom_paths: selectedPaths(),
    boot_guard: state.bootGuard,
    unattend: unattendRequest(),
  });

  // ---- Drives ----------------------------------------------------------------------------------------
  async function loadDrives() {
    driveError.textContent = "";
    try {
      drives = await listDrives();
    } catch (err) {
      driveError.textContent = `The drives could not be listed: ${err}`;
      return;
    }
    if (state.drive && !drives.some((d) => d.root === state.drive!.root && usable(d))) state.drive = null;
    // Preview only: `?mock&step=3&drive=E` picks a drive so the pre-flight card can be looked at.
    const wanted = previewMode ? new URLSearchParams(location.search).get("drive") : null;
    if (wanted && !state.drive) state.drive = drives.find((d) => d.root.toLowerCase().startsWith(wanted.toLowerCase()) && usable(d)) ?? null;
    paintDrives();
  }

  const usable = (d: DriveInfo) => d.ready && !d.is_system && d.kind !== "network";

  function paintDrives() {
    const rows = drives.map((d) => {
      const li = el("li", "row");
      const radio = el("input");
      radio.type = "radio";
      radio.name = "drive";
      radio.checked = state.drive?.root === d.root;
      radio.disabled = !usable(d) || building;
      radio.setAttribute("aria-label", `Use drive ${d.root}`);
      radio.addEventListener("change", () => {
        state.drive = d;
        refreshPlan();
        paintDrives();
      });
      const main = el("div", "row-main");
      main.append(el("div", "row-title", `${d.root} ${d.label}`.trim()));
      const facts = [d.kind, d.filesystem, d.ready ? `${formatBytes(d.free_bytes)} free of ${formatBytes(d.total_bytes)}` : null].filter(Boolean).join(", ");
      main.append(el("div", "row-sub", facts));
      const note = d.is_system ? "This is the Windows drive; a reinstall erases it." : !d.ready ? (d.note ?? "The drive did not answer.") : d.kind === "network" ? "Network drives are not supported." : d.note;
      if (note) main.append(el("div", "row-sub", note));
      const side = el("div", "row-side");
      if (usable(d) && isFatFamily(d.filesystem)) side.append(pill("Splits at 2 GiB", "quiet", "FAT drives cannot hold files of 4 GiB or more, so large items are cut into parts"));
      li.append(radio, main, side);
      return li;
    });
    driveList.replaceChildren(...(rows.length ? rows : [el("li", "empty", "No drives found. Plug in the USB stick and press Refresh.")]));
    paintGauge();
    paintPreflight();
  }

  // ---- Plan ---------------------------------------------------------------------------------------------
  let planToken = 0;
  const refreshPlan = debounce(async () => {
    if (!state.drive || building) return;
    const token = ++planToken;
    preflightBody.replaceChildren(el("p", "hint", "Measuring what will be copied…"));
    try {
      const plan = await planBackup(request());
      if (token !== planToken) return;
      lastPlan = plan;
      state.plan = plan;
    } catch (err) {
      if (token !== planToken) return;
      lastPlan = null;
      preflightBody.replaceChildren(el("div", "alert alert-bad", `The plan could not be made: ${err}`));
      return;
    }
    paintPreflight();
    paintGauge();
  }, 200);

  function paintGauge(extra: Partial<GaugeModel> = {}) {
    const d = state.drive;
    if (!d) {
      ctx.gauge.set({ driveName: null, total: 0 });
      return;
    }
    ctx.gauge.set({
      driveName: d.root,
      total: d.total_bytes,
      previous: lastPlan?.previous_bundle_bytes ?? 0,
      build: lastPlan?.estimated_compressed_bytes ?? 0,
      buildIsEstimate: true,
      fat32: lastPlan?.fat32_split ?? isFatFamily(d.filesystem),
      fraction: 0,
      verifying: false,
      ...extra,
    });
  }

  function paintPreflight() {
    const d = state.drive;
    if (!d) {
      preflightBody.replaceChildren(el("p", "hint", "Choose a drive to see whether everything fits."));
      return;
    }
    const plan = lastPlan;
    if (!plan) return;
    const sourceBytes = plan.sources.reduce((n, s) => n + s.size_bytes, 0);
    const files = plan.sources.reduce((n, s) => n + s.file_count, 0);
    const fits = plan.free_bytes >= plan.required_bytes;
    const card = el("div", "card");
    const facts = el("dl", "facts");
    const add = (k: string, v: string, tone = "") => {
      facts.append(el("dt", "", k), el("dd", tone, v));
    };
    add("Selected", `${plan.sources.length} item${plan.sources.length === 1 ? "" : "s"}, ${formatBytes(sourceBytes)}, ${formatCount(files)} files${plan.reinstall_only.length ? `, ${plan.reinstall_only.length} reinstall-only` : ""}`);
    add("Compressed size", `about ${formatBytes(plan.estimated_compressed_bytes)} (an estimate; the exact size is known after the build)`);
    add("Free on the drive", formatBytes(plan.free_bytes));
    add(
      "Space needed",
      `${formatBytes(plan.required_bytes)} ${fits ? "(fits)" : "(does not fit)"}`,
      fits ? "ok" : "bad",
    );
    add(
      "Existing bundle",
      plan.previous_bundle_bytes > 0
        ? `${formatBytes(plan.previous_bundle_bytes)} on the drive now. It stays until the new bundle is verified, so both are counted above.`
        : "None on this drive.",
    );
    add(
      "FAT32 splitting",
      plan.fat32_split
        ? `${plan.filesystem ?? "FAT"}: items over 2 GiB are cut into .part files. No reformat is needed.`
        : `Not needed (${plan.filesystem ?? "unknown file system"} holds files of any size).`,
    );
    card.append(facts);
    const extras: string[] = [];
    if (state.bootGuard) extras.push("a copy of the Linux boot files");
    const u = unattendRequest();
    if (u) extras.push(["autounattend.xml", "autoinstall.yaml", "ks.cfg"].filter((_, i) => [u.windows, u.ubuntu, u.fedora][i]).join(", "));
    if (extras.length) card.append(el("p", "hint small", `Also included: ${extras.join("; ")}.`));
    const parts: HTMLElement[] = [card];
    if (plan.problems.length) {
      const box = el("div", "alert alert-bad");
      box.append(el("h3", "", "Fix this before building"), ...plan.problems.map((p) => el("p", "", p)));
      parts.push(box);
    }
    if (plan.notes.length) {
      const box = el("div", "alert alert-caution");
      box.append(...plan.notes.map((n) => el("p", "", n)));
      parts.push(box);
    }
    preflightBody.replaceChildren(...parts);
    paintRisk();
    updateButton();
  }

  function paintRisk() {
    const risks = unselectedRisks();
    if (!risks.length) {
      risk.replaceChildren();
      return;
    }
    const box = el("div", "alert alert-caution");
    const list = el("ul", "row-lines");
    for (const r of risks) {
      const li = el("li");
      li.append(el("span", "mono", r.path), el("span", "", `${formatBytes(r.bytes)}, ${formatCount(r.files)} files`));
      list.append(li);
    }
    const label = el("label");
    label.style.display = "flex";
    label.style.gap = "8px";
    label.style.marginTop = "8px";
    ackBox.checked = ack;
    ackBox.onchange = () => {
      ack = ackBox.checked;
      updateButton();
    };
    label.append(ackBox, "I checked these folders and I am leaving them out on purpose.");
    box.append(el("h3", "", "Left behind: this data will be lost"), list, label);
    risk.replaceChildren(box);
  }

  function updateButton() {
    const risks = unselectedRisks().length > 0;
    const plan = lastPlan;
    const ready = !!state.drive && !!plan && plan.problems.length === 0 && (!risks || ack) && !building;
    buildBtn.disabled = !ready;
    hint.textContent = building
      ? ""
      : !state.drive
        ? "Choose a drive first."
        : plan && plan.problems.length
          ? "Fix the problems above first."
          : risks && !ack
            ? "Confirm the folders you are leaving out."
            : "";
  }

  // ---- Build ------------------------------------------------------------------------------------------------
  function paintProgress(e: TelemetryEvent) {
    if (e.track !== "build") return;
    progress.hidden = false;
    const verifying = e.stage === "verify_bundle";
    const phase = verifying
      ? `Checking ${e.item ?? "the chunks"} against its blake3 checksum (${e.done} of ${e.total})`
      : e.state === "started"
        ? "Writing the program, boot snapshot and manifest"
        : `Compressing ${e.item ?? ""} (${e.done + 1} of ${e.total})`.replace("  ", " ");
    const fraction = e.bytes_total > 0 ? e.bytes_done / e.bytes_total : 0;
    const stats = [e.throughput_bps ? formatRate(e.throughput_bps) : null, e.eta_secs != null ? formatEta(e.eta_secs) : null].filter(Boolean).join(", ");
    const line = el("div", "meter-line");
    line.append(el("span", "", phase), el("span", "stat", stats));
    const bar = el("div", `bar${verifying ? " is-verifying" : ""}`);
    const fill = el("span");
    fill.style.width = `${Math.round(fraction * 100)}%`;
    bar.append(fill);
    bar.setAttribute("role", "progressbar");
    bar.setAttribute("aria-valuenow", String(Math.round(fraction * 100)));
    progress.replaceChildren(line, bar);
    paintGauge({ fraction, verifying });
  }
  void onBuildTelemetry(paintProgress);

  async function build() {
    if (!state.drive || building) return;
    building = true;
    resultBox.replaceChildren();
    buildBtn.disabled = true;
    cancelBtn.hidden = false;
    paintDrives();
    try {
      const result = await startBackup(request());
      finish(result);
    } catch (err) {
      const text = String(err);
      resultBox.replaceChildren(
        text.includes("cancelled")
          ? alertBox("alert alert-caution", "Cancelled", "The build was stopped. The bundle that was on the drive before is untouched.")
          : alertBox("alert alert-bad", "The bundle was not built", text),
      );
      paintGauge();
    } finally {
      building = false;
      cancelBtn.hidden = true;
      progress.hidden = true;
      paintDrives();
      refreshPlan();
    }
  }

  function alertBox(cls: string, title: string, body: string): HTMLElement {
    const box = el("div", cls);
    box.append(el("h3", "", title), ...body.split("\n").map((l) => el("p", "", l)));
    return box;
  }

  function finish(r: BackupResult) {
    ctx.markDone(STEP.build);
    paintGauge({ previous: 0, build: r.compressed_bytes, buildIsEstimate: false, fraction: 1, verifying: true });
    const box = el("div", "alert alert-ok");
    box.append(el("h3", "", "The bundle is ready and verified"));
    const facts = el("dl", "facts");
    const add = (k: string, v: string) => facts.append(el("dt", "", k), el("dd", "", v));
    add("Location", r.backup_dir);
    add("Size", `${formatBytes(r.compressed_bytes)} compressed from ${formatBytes(r.original_bytes)}`);
    add("Contents", `${formatCount(r.file_count)} files in ${r.blob_count} blob${r.blob_count === 1 ? "" : "s"}`);
    if (r.boot_guard_loaders) add("Boot files", r.boot_guard_loaders.length ? r.boot_guard_loaders.map((l) => `/EFI/${l}`).join(", ") : "no Linux boot folders found");
    if (r.unattend_files.length) add("Install files", r.unattend_files.join("\n"));
    box.append(facts);
    if (r.skipped_files.length) box.append(el("p", "small", `${r.skipped_files.length} file${r.skipped_files.length === 1 ? " was" : "s were"} locked or unreadable and left out.`));
    const parts: HTMLElement[] = [box];
    if (r.warnings.length) {
      const w = el("div", "alert alert-caution");
      w.append(el("h3", "", "Things to know"), ...r.warnings.map((x) => el("p", "", x)));
      parts.push(w);
    }
    const next = el("div", "footer-actions");
    next.append(el("span", "hint", "Eject the drive, reinstall, then run PRE from it."), el("span", "spacer"), button("Open the restore step", "btn", () => ctx.go(STEP.restore)));
    parts.push(next);
    resultBox.replaceChildren(...parts);
  }

  return {
    title: "Build the bundle",
    sub: "USB drive, pre-flight",
    page,
    onShow() {
      void loadDrives().then(() => refreshPlan());
      paintPreflight();
      updateButton();
    },
  };
}
