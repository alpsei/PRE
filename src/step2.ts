// Step 2: dual-boot protection and the optional zero-touch install files.
import { button, debounce, el, formatBytes, pill, toggle } from "./dom";
import { previewBootGuard, previewUnattend } from "./ipc";
import { notify, state, STEP, unattendRequest } from "./state";
import type { BootGuardPreview, UnattendPreview } from "./types";
import type { Ctx, Step } from "./wizard";

export function createStep2(ctx: Ctx): Step {
  const page = el("section", "page");
  const head = el("header", "page-head");
  head.append(
    el("h1", "", "Check what a reinstall can break"),
    el("p", "lead", "A clean Windows install can overwrite the boot files of a Linux system on the same computer. PRE can keep a copy of them, and can prepare install files that never touch your partitions."),
  );

  // ---- Boot guard ---------------------------------------------------------------------------------
  const boot = el("section", "section");
  boot.append(
    el("h2", "", "Dual-boot protection"),
    el("p", "hint", "Looks at the EFI partition, the small disk area that holds the boot files of every installed system."),
  );
  const bootToggleHost = el("div");
  const bootResult = el("div");
  const check = button("Check this computer", "btn", () => void runCheck());
  const checkNote = el("span", "hint small", "Needs administrator rights. The partition is only read, then released.");
  const checkRow = el("div", "field-row");
  checkRow.style.alignItems = "center";
  checkRow.append(check, checkNote);
  boot.append(bootToggleHost, checkRow, bootResult);

  function paintBootToggle() {
    bootToggleHost.replaceChildren(
      toggle("Back up the boot files of other systems", state.bootGuard, (on) => {
        state.bootGuard = on;
        notify();
      }, "Copies folders such as /EFI/ubuntu and remembers the partition ID, so they can be put back after the install."),
    );
  }

  async function runCheck() {
    check.disabled = true;
    bootResult.replaceChildren(el("p", "hint", "Reading the EFI partition…"));
    try {
      paintBoot(await previewBootGuard());
    } catch (err) {
      bootResult.replaceChildren(el("div", "alert alert-bad", `The check failed: ${err}`));
    } finally {
      check.disabled = false;
    }
  }

  function paintBoot(p: BootGuardPreview) {
    if (!p.available) {
      const box = el("div", "alert alert-caution");
      box.append(el("h3", "", "The EFI partition could not be read"), el("p", "", p.reason ?? "Unknown reason."));
      box.append(el("p", "", "Without it, boot files cannot be backed up. Everything else in the backup still works. Reopen PRE as administrator to try again."));
      bootResult.replaceChildren(box);
      return;
    }
    const list = el("ul", "rows");
    for (const d of p.efi_dirs) {
      const li = el("li", "row");
      li.style.gridTemplateColumns = "minmax(0, 1fr) auto";
      const main = el("div", "row-main");
      main.append(el("div", "row-title mono", `/EFI/${d.name}`));
      if (d.note) main.append(el("div", "row-sub", d.note));
      li.append(main, d.backed_up ? pill("Will be backed up", "ok") : pill(d.name.toLowerCase() === "microsoft" ? "Untouched" : "Left alone", "quiet"));
      list.append(li);
    }
    const summary = el("div", "alert alert-ok");
    summary.append(
      el("h3", "", "/EFI/Microsoft is never touched"),
      el("p", "", "Windows owns that folder. PRE does not read it for the backup and does not write it when restoring."),
    );
    const meta = el("p", "hint small", [p.esp_uuid ? `Partition ID ${p.esp_uuid}` : "Partition ID unknown", p.firmware_entries.length ? `Boot menu: ${p.firmware_entries.join(", ")}` : ""].filter(Boolean).join(". "));
    const backed = p.efi_dirs.filter((d) => d.backed_up).length;
    bootResult.replaceChildren(summary, backed ? list : el("p", "hint", "No Linux boot folders were found, so there is nothing to back up here."), meta);
  }

  // ---- Unattended exports ----------------------------------------------------------------------------
  const un = el("section", "section");
  un.append(
    el("h2", "", "Zero-touch install files"),
    el("p", "hint", "Optional. Put these next to the bundle on the USB stick and the installer answers its language and account questions itself, then starts the restore."),
  );
  const toggles = el("div");
  const options = el("details");
  const optionsBody = el("div");
  optionsBody.style.display = "grid";
  optionsBody.style.gap = "10px";
  optionsBody.style.maxWidth = "420px";
  optionsBody.style.margin = "10px 0";
  options.append(el("summary", "hint", "Language and time zone"), optionsBody);
  const verdict = el("div");

  const refreshVerdict = debounce(async () => {
    const request = unattendRequest();
    if (!request) {
      verdict.replaceChildren(el("p", "hint", "No install files selected."));
      return;
    }
    try {
      paintVerdict(await previewUnattend(request));
    } catch (err) {
      verdict.replaceChildren(el("div", "alert alert-bad", `These settings cannot be written: ${err}`));
    }
  }, 150);

  function paintVerdict(p: UnattendPreview) {
    const list = el("ul", "rows");
    for (const f of p.files) {
      const li = el("li", "row");
      li.style.gridTemplateColumns = "minmax(0, 1fr) auto";
      const main = el("div", "row-main");
      main.append(el("div", "row-title mono", f.file), el("div", "row-sub", `${formatBytes(f.bytes)}, checked after it was generated`));
      if (f.problems.length) main.append(el("div", "row-sub", `Found: ${f.problems.join(", ")}`));
      li.append(main, f.interactive_partitioning ? pill("You choose the disk", "ok") : pill("Touches partitions", "bad"));
      list.append(li);
    }
    const box = el("div", p.all_interactive ? "alert alert-ok" : "alert alert-bad");
    box.append(
      el("h3", "", p.all_interactive ? "Partitioning stays manual" : "Do not use these files"),
      el(
        "p",
        "",
        p.all_interactive
          ? "Every installer will still ask where to install. PRE never partitions or formats a disk, so a Linux partition cannot be wiped by an answer file."
          : "At least one file contains a disk directive. They were not meant to; report this before you use them.",
      ),
    );
    verdict.replaceChildren(box, list);
  }

  function paintUnattend() {
    const u = state.unattend;
    const set = (key: "windows" | "ubuntu" | "fedora") => (on: boolean) => {
      u[key] = on;
      refreshVerdict();
      notify();
    };
    toggles.replaceChildren(
      toggle("Windows: autounattend.xml", u.windows, set("windows"), "Skips the language and licence screens, then starts PRE at first sign-in."),
      toggle("Ubuntu: autoinstall.yaml", u.ubuntu, set("ubuntu"), "Disk and account questions stay on screen."),
      toggle("Fedora: ks.cfg", u.fedora, set("fedora"), "The installation destination screen stays on screen."),
      toggle("Run the restore as a rehearsal", u.dry_run, (on) => {
        u.dry_run = on;
        refreshVerdict();
      }, "The install files start the restore with --dry-run: it checks everything and changes nothing."),
    );
    const field = (label: string, value: string, set: (v: string) => void) => {
      const wrap = el("label", "small");
      wrap.append(label);
      const input = el("input", "field");
      input.value = value;
      input.addEventListener("input", () => {
        set(input.value.trim());
        refreshVerdict();
      });
      wrap.append(input);
      return wrap;
    };
    optionsBody.replaceChildren(
      field("Windows language, e.g. en-US", u.language, (v) => (u.language = v)),
      field("Windows time zone, e.g. UTC", u.windows_time_zone, (v) => (u.windows_time_zone = v)),
      field("Linux locale, e.g. en_US.UTF-8", u.locale, (v) => (u.locale = v)),
      field("Linux keyboard layout, e.g. us", u.keyboard, (v) => (u.keyboard = v)),
      field("Linux time zone, e.g. UTC", u.linux_time_zone, (v) => (u.linux_time_zone = v)),
    );
  }
  un.append(toggles, options, verdict);

  const actions = el("div", "footer-actions");
  actions.append(
    button("Back", "btn", () => ctx.go(STEP.scan)),
    el("span", "spacer"),
    button("Continue to the USB stick", "btn btn-primary", () => {
      ctx.markDone(STEP.safety);
      ctx.go(STEP.build);
    }),
  );

  page.append(head, boot, un, actions);
  return {
    title: "Safety check",
    sub: "Boot files, install files",
    page,
    onShow() {
      paintBootToggle();
      paintUnattend();
      refreshVerdict();
    },
  };
}
