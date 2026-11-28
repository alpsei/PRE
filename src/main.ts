import { el } from "./dom";
import { getLaunchInfo, previewMode } from "./ipc";
import { state } from "./state";
import { mountWizard } from "./wizard";

window.addEventListener("DOMContentLoaded", async () => {
  const root = document.getElementById("app")!;
  try {
    state.launch = await getLaunchInfo();
  } catch {
    // Opened in a plain browser without `?mock`: there is no backend to talk to.
    const box = el("div", "alert alert-bad");
    box.style.margin = "40px";
    box.append(el("h3", "", "PRE needs its application window"), el("p", "", "Start PRE from its program file. To look at the screens with sample data, add ?mock to the address."));
    root.append(box);
    return;
  }
  const wizard = mountWizard(root);
  // Started with --auto-restore: open on the restore step (it starts by itself).
  if (state.launch.auto_restore) wizard.go(4);
  // Preview only: `?mock&step=3` opens that step directly.
  const jump = previewMode ? Number(new URLSearchParams(location.search).get("step")) : 0;
  // Wait for the sample scan so the later steps have a selection to show.
  if (jump >= 1 && jump <= 4) window.setTimeout(() => wizard.go(jump), jump === 1 ? 0 : 1500);
});
