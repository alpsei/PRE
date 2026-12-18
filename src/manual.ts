// The "needs manual installation" list of the restore report (step 4).
import { el } from "./dom";
import type { PipelineReport } from "./types";

/** Apps nothing could install: kept as a list, so none is lost. */
export function manualList(r: PipelineReport): HTMLElement {
  const section = el("div", "alert alert-caution manual-list");
  section.append(
    el("h3", "", r.dry_run ? "Would need manual installation" : "Needs manual installation"),
    el("p", "small", `${r.manual.length} app${r.manual.length === 1 ? "" : "s"} could not be installed automatically. Their settings were still restored; install the program itself by hand.`),
  );
  const ul = el("ul", "items");
  for (const m of r.manual) {
    const li = el("li", "item");
    li.append(el("span", "item-name", m.name), el("span", "item-detail", [m.hint, m.reason].filter(Boolean).join(". ")));
    ul.append(li);
  }
  section.append(ul);
  return section;
}
