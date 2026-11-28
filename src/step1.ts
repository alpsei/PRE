// Step 1: choose the target system, the apps and the folders to keep.
import { applyPreview, mountApps, previewInput, selectedApps } from "./apps";
import { button, debounce, el } from "./dom";
import { previewMigration } from "./ipc";
import { notify, state, STEP } from "./state";
import { mountStorage, selectedPaths } from "./storage";
import type { TargetKind } from "./types";
import type { Ctx, Step } from "./wizard";

const TARGETS: { id: TargetKind; label: string; hint: string }[] = [
  { id: "windows", label: "Windows", hint: "Same system: apps are reinstalled with winget and every setting comes back." },
  { id: "ubuntu", label: "Ubuntu / Debian", hint: "Apps are matched to apt packages (or Flatpak); only settings that work on Linux move." },
  { id: "fedora", label: "Fedora", hint: "Apps are matched to dnf packages (or Flatpak); only settings that work on Linux move." },
  { id: "arch", label: "Arch", hint: "Apps are matched to pacman packages (or Flatpak); only settings that work on Linux move." },
];

export function createStep1(ctx: Ctx): Step {
  const page = el("section", "page");
  const head = el("header", "page-head");
  head.append(
    el("h1", "", "Choose what to keep"),
    el("p", "lead", "Pick the apps and folders that should survive the reinstall. Anything you leave out is lost when the disk is wiped."),
  );

  // Target system
  const targetBox = el("section", "section");
  targetBox.append(el("h2", "", "Restore onto"));
  const targetHint = el("p", "hint");
  const group = el("div", "segmented");
  group.setAttribute("role", "radiogroup");
  group.setAttribute("aria-label", "Restore onto");
  for (const t of TARGETS) {
    const label = el("label");
    const input = el("input");
    input.type = "radio";
    input.name = "target-os";
    input.value = t.id;
    input.checked = t.id === state.target;
    input.addEventListener("change", () => {
      state.target = t.id;
      targetHint.textContent = t.hint;
      void refreshPreview();
      notify();
    });
    label.append(input, el("span", "", t.label));
    group.append(label);
  }
  targetHint.textContent = TARGETS.find((t) => t.id === state.target)!.hint;
  targetBox.append(group, targetHint);

  // Apps
  const appsBox = el("section", "section");
  appsBox.append(
    el("h2", "", "Apps and their settings"),
    el("p", "hint", "The badge says whether the same app exists on the system you restore onto."),
  );
  const appsBody = el("div");
  appsBox.append(appsBody);

  // Folders
  const foldersBox = el("section", "section");
  foldersBox.append(el("h2", "", "Folders"), el("p", "hint", "Documents, pictures and anything else of yours. Large folders you leave out are flagged."));
  const foldersBody = el("div");
  foldersBox.append(foldersBody);

  const summary = el("span", "hint");
  const next = button("Continue to safety check", "btn btn-primary", () => {
    ctx.markDone(STEP.scan);
    ctx.go(STEP.safety);
  });
  const actions = el("div", "footer-actions");
  actions.append(summary, el("span", "spacer"), next);

  let askedFor = -1;
  async function refreshPreview() {
    const apps = previewInput();
    if (!apps.length) return;
    askedFor = apps.length;
    try {
      applyPreview(await previewMigration(state.target, apps));
    } catch (err) {
      summary.textContent = `The compatibility check failed: ${err}`;
    }
  }
  const refreshSoon = debounce(() => void refreshPreview(), 120);

  function changed() {
    const apps = selectedApps().length;
    const folders = selectedPaths().length;
    next.disabled = apps + folders === 0;
    summary.textContent =
      apps + folders === 0 ? "Select at least one app or folder." : `${apps} app${apps === 1 ? "" : "s"} and ${folders} folder${folders === 1 ? "" : "s"} selected`;
    // The scan finishing (a new list of apps) is the moment to ask for badges.
    if (previewInput().length !== askedFor) refreshSoon();
  }

  mountApps(appsBody, changed);
  void mountStorage(foldersBody, changed).catch((err) => {
    foldersBody.append(el("p", "alert alert-bad", `The folder tree could not load: ${err}`));
  });
  changed();

  page.append(head, targetBox, appsBox, foldersBox, actions);
  return { title: "Scan and select", sub: "Apps, settings, folders", page };
}
