// Step 4: restore. Opens by itself when PRE was started with --auto-restore. Track A (offline) and
// Track B (online) run side by side and stream telemetry; Track B items can be skipped or retried.
import { button, el, formatBytes, formatEta, formatRate, toggle } from "./dom";
import { createDiagnoseBox, issuesFromReport } from "./agent";
import { manualList } from "./manual";
import { cancelJob, controlItem, detectBackups, onRestoreTelemetry, readRescueScript, startAutoRestore } from "./ipc";
import { state, STEP } from "./state";
import type { BackupSummary, ItemState, PipelineReport, RescueInfo, Stage, TelemetryEvent } from "./types";
import type { Ctx, Step } from "./wizard";

type RowState = ItemState | "running";

interface Row {
  key: string;
  label: string;
  track: "a" | "b";
  stage: Stage;
  state: RowState;
  detail: string;
  attempt: [number, number] | null;
  /** The person pressed Skip; the pipeline reports it when it gets there. */
  skipRequested: boolean;
}

const GROUPS: { track: "a" | "b"; stage: Stage; title: string }[] = [
  { track: "a", stage: "files", title: "Files and settings" },
  { track: "a", stage: "registry", title: "Registry" },
  { track: "a", stage: "boot_guard", title: "Boot partition" },
  { track: "b", stage: "packages", title: "Packages" },
  { track: "b", stage: "extensions", title: "VS Code extensions" },
];

const GLYPH: Record<RowState, [string, string, string]> = {
  planned: ["", "glyph-waiting", "Waiting"],
  waiting: ["", "glyph-waiting", "Waiting"],
  started: ["", "glyph-running", "Working"],
  running: ["", "glyph-running", "Working"],
  progress: ["", "glyph-running", "Working"],
  done: ["✓", "glyph-done", "Done"],
  skipped: ["–", "glyph-skipped", "Skipped"],
  retrying: ["↻", "glyph-retrying", "Retrying"],
  failed: ["✕", "glyph-failed", "Failed"],
};

export function createStep4(ctx: Ctx): Step {
  const page = el("section", "page");
  const head = el("header", "page-head");
  head.append(
    el("h1", "", "Restore"),
    el("p", "lead", "Files and settings come back first, without a network. Packages and extensions follow as soon as the computer is online."),
  );

  // ---- Source and mode ------------------------------------------------------------------------------
  const source = el("section", "section");
  const sourceBody = el("div");
  source.append(el("h2", "", "Backup to restore"), sourceBody);

  const dryHost = el("div");
  const dry = el("section", "section");
  dry.append(dryHost);

  const startBtn = button("Start restore", "btn btn-primary", () => void start());
  const cancelBtn = button("Stop", "btn btn-danger", () => void cancelJob());
  cancelBtn.hidden = true;
  const runHint = el("span", "hint small");
  const actions = el("div", "footer-actions");
  actions.append(runHint, el("span", "spacer"), cancelBtn, startBtn);

  // ---- Live view ----------------------------------------------------------------------------------------
  const gateHost = el("div");
  const rescueHost = el("div");
  const tracks = el("div", "tracks");
  tracks.hidden = true;
  const trackA = el("section", "track");
  const trackB = el("section", "track");
  tracks.append(trackA, trackB);
  const strip = el("p", "summary-strip");
  strip.hidden = true;
  const outcome = el("div");

  page.append(head, source, dry, actions, gateHost, rescueHost, tracks, strip, outcome);

  // ---- State -----------------------------------------------------------------------------------------------------
  let backups: BackupSummary[] = [];
  let chosen: string | null = null;
  let dryRun = false;
  /** Let the fallback chain install Scoop when it is missing (off unless ticked). */
  let installScoop = false;
  let running = false;
  const rows = new Map<string, Row>();
  let networkLine: { text: string; online: boolean } | null = null;
  let gateText = "";
  let rescueShown: string | null = null;
  let last: TelemetryEvent | null = null;
  let launchHandled = false;

  const lockedDry = () => state.launch.auto_restore && state.launch.dry_run;

  function paintSource() {
    if (running) {
      // While it runs, the list of backups is just noise: say what is being restored.
      sourceBody.replaceChildren(el("p", "hint", `Restoring from ${chosen ?? "the backup next to PRE"}.`));
      return;
    }
    const items: HTMLElement[] = [];
    if (state.launch.auto_restore) {
      items.push(el("p", "hint", `PRE was started to restore automatically${state.launch.bundle ? ` from ${state.launch.bundle}` : ""}.`));
    }
    const list = el("ul", "rows");
    for (const b of backups) {
      const li = el("li", "row");
      const radio = el("input");
      radio.type = "radio";
      radio.name = "backup";
      radio.checked = chosen === b.backup_dir;
      radio.disabled = running || !!b.error;
      radio.setAttribute("aria-label", `Restore ${b.backup_dir}`);
      radio.addEventListener("change", () => (chosen = b.backup_dir));
      const main = el("div", "row-main");
      main.append(el("div", "row-title mono", b.backup_dir));
      main.append(
        el("div", "row-sub", b.error ?? `${b.created_at ?? "unknown date"}, ${b.app_count} app entries, ${b.data_count} folders, ${formatBytes(b.compressed_bytes)} compressed`),
      );
      li.append(radio, main, el("span"));
      list.append(li);
    }
    items.push(backups.length ? list : el("p", "hint", "No backup found on the connected drives. Plug in the USB stick, or type the folder below."));
    const form = el("div", "field-row");
    const input = el("input", "field");
    input.placeholder = String.raw`E:\PRE_RECOVERY`;
    input.setAttribute("aria-label", "Backup folder");
    input.disabled = running;
    input.addEventListener("input", () => {
      chosen = input.value.trim() || null;
      list.querySelectorAll<HTMLInputElement>("input[type=radio]").forEach((r) => (r.checked = false));
    });
    form.append(input, button("Look again", "btn", () => void loadBackups()));
    items.push(form);
    sourceBody.replaceChildren(...items);
  }

  function paintDry() {
    const locked = lockedDry() || running;
    const box = el("div", `dryrun${dryRun ? " is-on" : ""}`);
    const text = el("div");
    text.append(
      el("strong", "", "Simulate restore (dry run)"),
      el("div", "hint", dryRun
        ? "On. PRE checks every file and plan and reports what it would do. Nothing is written, installed or registered, and it does not wait for the network."
        : "Off. The restore will write files, change settings and install software."),
    );
    box.append(text, toggle(dryRun ? "On" : "Off", dryRun, (on) => {
      dryRun = on;
      startBtn.textContent = on ? "Run simulation" : "Start restore";
      paintDry();
    }));
    const input = box.querySelector<HTMLInputElement>("input")!;
    input.disabled = locked;
    input.setAttribute("aria-label", "Simulate restore (dry run)");
    const scoopBox = el("div", "dryrun");
    const scoopText = el("div");
    scoopText.append(
      el("strong", "", "Allow Scoop as a fallback"),
      el("div", "hint", "Apps winget does not have are tried with Scoop next, then Chocolatey (only if it is already installed). Scoop is not on a fresh Windows: turn this on to let PRE download and install it from get.scoop.sh."),
    );
    scoopBox.append(scoopText, toggle(installScoop ? "On" : "Off", installScoop, (on) => {
      installScoop = on;
      paintDry();
    }));
    const scoopInput = scoopBox.querySelector<HTMLInputElement>("input")!;
    scoopInput.disabled = running;
    scoopInput.setAttribute("aria-label", "Allow PRE to install Scoop");
    dryHost.replaceChildren(box, scoopBox);
  }

  async function loadBackups() {
    try {
      const found = await detectBackups();
      backups = found.backups;
      chosen = chosen ?? found.launch_backup ?? state.launch.bundle ?? backups.find((b) => !b.error)?.backup_dir ?? null;
    } catch (err) {
      sourceBody.replaceChildren(el("div", "alert alert-bad", `The search for backups failed: ${err}`));
      return;
    }
    paintSource();
  }

  // ---- Telemetry -------------------------------------------------------------------------------------------------------
  const keyOf = (track: string, stage: string, label: string) => `${track}|${stage}|${label}`;

  function apply(e: TelemetryEvent) {
    last = e;
    if (e.rescue) void showRescue(e.rescue);

    if (e.track === "gate") {
      gateText =
        e.state === "failed" ? `Damaged data found: ${e.detail ?? ""}` : e.state === "done" ? (e.detail ?? "Every chunk matches its checksum.") : `Checking every chunk with blake3 (${e.done} of ${e.total || "?"})`;
      paintGate(e);
      return;
    }
    if (e.track !== "a" && e.track !== "b") return;
    tracks.hidden = false;

    if (e.item === "network") {
      networkLine = { text: e.state === "waiting" ? (e.detail ?? "Waiting for the network") : e.state === "done" ? "Online: installing now" : "Waiting for the network", online: e.state === "done" };
      paintTracks();
      return;
    }
    if (e.stage === "finished" || !e.item) {
      paintTracks();
      return;
    }
    const key = keyOf(e.track, e.stage, e.item);
    let row = rows.get(key);
    // A batch announces several names at once; only rows that were announced are shown.
    if (!row && e.state === "started") return;
    if (!row) {
      row = { key, label: e.item, track: e.track, stage: e.stage, state: "planned", detail: "", attempt: null, skipRequested: false };
      rows.set(key, row);
    }
    const next: RowState = e.state === "progress" ? "running" : e.state;
    // Progress and Planned must not undo a final state.
    const isFinal = (s: RowState) => s === "done" || s === "skipped" || s === "failed";
    if (!(isFinal(row.state) && (next === "running" || next === "planned" || next === "started"))) row.state = next;
    if (e.detail && e.state !== "progress") row.detail = e.detail;
    row.attempt = e.attempt ?? row.attempt;
    paintTracks();
    paintStrip();
  }

  function paintGate(e: TelemetryEvent) {
    if (e.state === "failed") {
      const box = el("div", "alert alert-bad");
      box.append(el("h3", "", "The backup is damaged. Nothing was written."), el("p", "", gateText), el("p", "", "Copy the backup to the drive again, or build a new bundle. PRE stopped before changing anything on this computer."));
      gateHost.replaceChildren(box);
      return;
    }
    gateHost.replaceChildren(el("p", "hint small", e.state === "done" ? `Backup verified: ${gateText}` : gateText));
  }

  function actionButtons(r: Row): HTMLElement {
    const box = el("span", "item-actions");
    const open = r.state === "planned" || r.state === "started" || r.state === "running" || r.state === "retrying" || r.state === "waiting";
    if (r.track === "b" && open && !r.skipRequested && !dryRun) {
      if (r.state === "retrying") {
        box.append(button("Retry now", "btn btn-quiet btn-small", () => void control(r, "retry")));
      }
      box.append(button("Skip", "btn btn-quiet btn-small", () => void control(r, "skip")));
    }
    return box;
  }

  async function control(r: Row, action: "skip" | "retry") {
    try {
      await controlItem(r.label, action);
      if (action === "skip") {
        r.skipRequested = true;
        r.detail = "Will be skipped";
      } else {
        r.detail = "Retrying without waiting";
      }
      paintTracks();
    } catch (err) {
      r.detail = `That did not work: ${err}`;
      paintTracks();
    }
  }

  function itemRow(r: Row): HTMLElement {
    const li = el("li", "item");
    const [char, cls, label] = GLYPH[r.state];
    const glyph = el("span", `glyph ${cls}`, char);
    glyph.setAttribute("role", "img");
    glyph.setAttribute("aria-label", label);
    // Package labels arrive as `Name (Manager id)`: show the name, and the package under it.
    const m = r.stage === "packages" ? /^(.*) \((\w+) (\S+)\)$/.exec(r.label) : null;
    const name = el("span", "item-name", m ? m[1] : r.label);
    li.append(glyph, name, actionButtons(r));
    const detail = r.state === "retrying" && r.attempt ? `Attempt ${r.attempt[0]} of ${r.attempt[1]}: ${r.detail}` : r.detail;
    const lines = [m ? `${m[2].toLowerCase()} ${m[3]}` : "", detail].filter(Boolean).join(". ");
    if (lines) li.append(el("span", "item-detail", lines));
    return li;
  }

  function paintTracks() {
    const section = (track: "a" | "b") => {
      const parts: HTMLElement[] = [];
      for (const g of GROUPS.filter((x) => x.track === track)) {
        const list = [...rows.values()].filter((r) => r.track === g.track && r.stage === g.stage);
        if (!list.length) continue;
        parts.push(el("h4", "group-title", g.title));
        const ul = el("ul", "items");
        ul.append(...list.map(itemRow));
        parts.push(ul);
      }
      return parts;
    };
    const head = (letter: string, title: string, sub: string) => {
      const h = el("div", "track-head");
      h.append(el("span", "track-letter", letter), el("h3", "", title));
      return [h, el("p", "track-sub", sub)];
    };
    const a = section("a");
    trackA.replaceChildren(...head("A", "Offline, right away", "Files, registry and boot partition"), ...(a.length ? a : [el("p", "hint small", "Nothing to restore here.")]));
    const net = networkLine ? el("div", `network-line${networkLine.online ? " is-online" : ""}`, networkLine.text) : null;
    const b = section("b");
    trackB.replaceChildren(...head("B", "Online, when connected", "Checks for a network every 3 seconds"), ...(net ? [net] : []), ...(b.length ? b : [el("p", "hint small", "Nothing to install.")]));
  }

  function paintStrip() {
    if (!last) return;
    const bits: string[] = [];
    const speed = last.throughput_bps ? formatRate(last.throughput_bps) : null;
    if (speed) bits.push(speed);
    if (last.eta_secs != null) bits.push(formatEta(last.eta_secs));
    if (last.items_per_min) bits.push(`${last.items_per_min.toFixed(1)} items per minute`);
    strip.hidden = bits.length === 0;
    strip.replaceChildren(el("span", "", "Now: "), el("strong", "", last.item && last.item !== "network" ? last.item : "working"), el("span", "", bits.length ? `  ${bits.join(", ")}` : ""));
  }

  async function showRescue(info: RescueInfo) {
    const sig = `${info.old_uuid}->${info.new_uuid}`;
    if (rescueShown === sig) return;
    rescueShown = sig;
    const box = el("div", "alert alert-caution");
    box.append(
      el("h3", "", "The boot partition has a new ID. Linux may not start until you fix it."),
      el("p", "", `The partition changed from ${info.old_uuid ?? "unknown"} to ${info.new_uuid ?? "unknown"}. A Linux system that mounts it by ID stops in emergency mode.`),
      el("p", "", "Start the Linux system from a live USB, copy the script below to it and run it with sudo. It changes only the boot partition line in /etc/fstab, after saving a backup copy."),
    );
    if (info.script_path) {
      box.append(el("p", "hint small mono", info.script_path));
      try {
        const script = await readRescueScript(info.script_path);
        const pre = el("pre", "", script);
        pre.tabIndex = 0;
        const copy = button("Copy script", "btn btn-small", () => {
          void navigator.clipboard?.writeText(script).then(() => (copy.textContent = "Copied"), () => (copy.textContent = "Copy failed: select the text instead"));
        });
        box.append(pre, copy);
      } catch (err) {
        box.append(el("p", "", `The script could not be shown here (${err}). It is saved in the boot_guard folder of the bundle as fix_fstab_uuid.sh.`));
      }
    }
    rescueHost.replaceChildren(box);
  }

  // ---- Run ------------------------------------------------------------------------------------------------------------------------
  async function start() {
    if (running) return;
    running = true;
    rows.clear();
    networkLine = null;
    last = null;
    rescueShown = null;
    gateText = "";
    gateHost.replaceChildren();
    rescueHost.replaceChildren();
    outcome.replaceChildren();
    strip.hidden = true;
    tracks.hidden = true;
    startBtn.disabled = true;
    cancelBtn.hidden = false;
    cancelBtn.textContent = dryRun ? "Stop" : "Stop and finish later";
    runHint.textContent = "";
    paintDry();
    paintSource();
    try {
      const report = await startAutoRestore({ dry_run: dryRun, bundle: chosen, target_user: state.launch.target_user, install_scoop: installScoop });
      done(report);
    } catch (err) {
      stopped(String(err));
    } finally {
      running = false;
      startBtn.disabled = false;
      cancelBtn.hidden = true;
      paintDry();
      paintSource();
    }
  }

  function stopped(text: string) {
    const cancelled = text.includes("cancelled");
    const box = el("div", cancelled ? "alert alert-caution" : "alert alert-bad");
    if (cancelled) {
      box.append(el("h3", "", "Stopped"), el("p", "", "Files and settings that were already restored stay. Anything still waiting (installs) was not run. Start again to continue; existing files are kept."));
    } else {
      box.append(el("h3", "", "The restore did not run"), ...text.split("\n").map((l) => el("p", "", l)));
    }
    outcome.replaceChildren(box);
  }

  function done(r: PipelineReport) {
    const all = [...r.files, ...r.registry, ...r.packages, ...r.extensions];
    const count = (s: string) => all.filter((o) => o.status === s).length;
    const failed = all.filter((o) => o.status === "failed");
    const box = el("div", failed.length ? "alert alert-caution" : "alert alert-ok");
    box.append(
      el("h3", "", r.dry_run ? "Simulation finished: nothing was changed" : failed.length ? "Restore finished with problems" : "Restore finished"),
      el(
        "p",
        "",
        `${count(r.dry_run ? "planned" : "done")} ${r.dry_run ? "planned" : "done"}, ${count("skipped")} skipped, ${failed.length} failed. ${r.gate.chunks_verified} chunk${r.gate.chunks_verified === 1 ? "" : "s"} verified (${formatBytes(r.gate.bytes_verified)}).`,
      ),
    );
    if (r.gate.legacy_unchecked) box.append(el("p", "hint small", "This is an older backup without checksums; it was checked by fully decoding it instead."));
    const files = r.files.filter((f) => f.files_filtered > 0);
    if (files.length) box.append(el("p", "small", `Left behind on purpose because they only work on ${r.source_os === "windows" ? "Windows" : "Linux"}: ${files.map((f) => `${f.files_filtered} in ${f.label}`).join(", ")}.`));
    for (const f of failed) box.append(el("p", "small", `${f.label}: ${f.detail}`));
    for (const w of r.warnings) box.append(el("p", "hint small", w));
    outcome.replaceChildren(box);
    if (r.manual?.length) outcome.append(manualList(r));
    if (failed.length || r.manual?.length) outcome.append(createDiagnoseBox(() => issuesFromReport(r)));
    ctx.markDone(STEP.restore);
  }

  void onRestoreTelemetry((e) => {
    if (running) apply(e);
  });

  return {
    title: "Restore",
    sub: "Offline first, then online",
    page,
    onShow() {
      if (!running) {
        void loadBackups();
        paintDry();
      }
      if (state.launch.auto_restore && !launchHandled) {
        launchHandled = true;
        dryRun = state.launch.dry_run;
        chosen = state.launch.bundle;
        startBtn.textContent = dryRun ? "Run simulation" : "Start restore";
        paintDry();
        // Started by --auto-restore: begin without waiting for a click.
        void loadBackups().then(() => void start());
      }
    },
  };
}
