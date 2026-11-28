// The bundle gauge: how the recovery bundle sits on the chosen drive. What is already there, what
// this build adds (cut by a tick at every 2 GiB on FAT drives, where each tick is a part file), and
// what stays free. It is also the build progress bar: the build segment fills, then re-fills green
// while every chunk is read back and checked.
import { el, formatBytes } from "./dom";
import { PART_SIZE } from "./state";

export interface GaugeModel {
  driveName: string | null;
  total: number;
  /** The bundle that is already on the drive. */
  previous: number;
  build: number;
  buildIsEstimate: boolean;
  fat32: boolean;
  /** 0..1 of the build segment that is written (or checked, while `verifying`). */
  fraction: number;
  verifying: boolean;
}

const EMPTY: GaugeModel = { driveName: null, total: 0, previous: 0, build: 0, buildIsEstimate: true, fat32: false, fraction: 0, verifying: false };
/// Ticks closer than this (percent of the bar) would blur into a solid line.
const MIN_TICK_GAP_PCT = 1.6;

export interface Gauge {
  el: HTMLElement;
  set(patch: Partial<GaugeModel>): void;
}

export function createGauge(): Gauge {
  const root = el("section", "gauge");
  root.setAttribute("aria-label", "Recovery bundle on the drive");
  const bar = el("div", "gauge-bar");
  bar.setAttribute("role", "img");
  const prev = el("div", "gauge-seg gauge-prev");
  const build = el("div", "gauge-seg gauge-build");
  const fill = el("div", "gauge-fill");
  build.append(fill);
  const ticks = el("div", "gauge-ticks");
  bar.append(prev, build, ticks);
  const legend = el("ul", "gauge-legend");
  const note = el("p", "gauge-note");
  root.append(el("h2", "", "Recovery bundle"), bar, legend, note);

  let model: GaugeModel = { ...EMPTY };

  function render() {
    const m = model;
    if (!m.driveName || m.total <= 0) {
      prev.style.width = build.style.width = "0";
      fill.style.width = "0";
      ticks.replaceChildren();
      bar.setAttribute("aria-label", "No drive chosen");
      legend.replaceChildren();
      note.textContent = "Choose a destination drive in step 3 to see how the bundle fits.";
      return;
    }
    const pct = (bytes: number) => Math.min(100, (bytes / m.total) * 100);
    const prevPct = pct(m.previous);
    const buildPct = Math.min(pct(m.build), 100 - prevPct);
    prev.style.width = `${prevPct}%`;
    build.style.width = `${buildPct}%`;
    fill.style.width = `${Math.round(Math.min(1, Math.max(0, m.fraction)) * 100)}%`;
    fill.classList.toggle("is-verifying", m.verifying);

    // One tick per 2 GiB part, only where the drive needs them.
    const marks: HTMLElement[] = [];
    let parts = 1;
    if (m.fat32 && m.build > PART_SIZE) {
      parts = Math.ceil(m.build / PART_SIZE);
      const gap = pct(PART_SIZE);
      if (gap >= MIN_TICK_GAP_PCT) {
        for (let i = 1; i < parts; i++) {
          const tick = el("span", "gauge-tick");
          tick.style.left = `${prevPct + pct(i * PART_SIZE)}%`;
          marks.push(tick);
        }
      }
    }
    ticks.replaceChildren(...marks);

    const free = Math.max(0, m.total - m.previous - m.build);
    const overflow = m.previous + m.build > m.total;
    const approx = m.buildIsEstimate ? "about " : "";
    const rows: [string, string, string][] = [];
    if (m.previous > 0) rows.push(["repeating-linear-gradient(135deg, #8d9099 0 3px, #a3a6ad 3px 6px)", "On the drive now", formatBytes(m.previous)]);
    rows.push([m.verifying ? "var(--verified)" : "var(--ink)", m.buildIsEstimate ? "This build (estimate)" : "This build", `${approx}${formatBytes(m.build)}`]);
    rows.push(["#d9d7cf", "Free after", overflow ? "none" : formatBytes(free)]);
    legend.replaceChildren(
      ...rows.map(([color, label, value]) => {
        const li = el("li");
        const sw = el("span", "swatch");
        sw.style.background = color;
        li.append(sw, `${label} `, el("strong", "", value));
        return li;
      }),
    );
    bar.setAttribute("aria-label", `${m.driveName}: ${formatBytes(m.previous)} on the drive, ${approx}${formatBytes(m.build)} for this build, ${formatBytes(free)} free`);
    if (overflow) {
      note.textContent = "The old and the new bundle do not fit together on this drive.";
      note.style.color = "var(--damaged)";
    } else {
      note.style.color = "";
      note.textContent = m.fat32
        ? parts > 1
          ? `${m.driveName} is FAT: large items are cut into ${parts} parts of 2 GiB (one tick each).`
          : `${m.driveName} is FAT: items over 2 GiB would be cut into parts.`
        : m.previous > 0
          ? "The old bundle stays until the new one is verified, so both must fit."
          : `${m.driveName} holds files of any size, so nothing is split.`;
    }
  }

  render();
  return {
    el: root,
    set(patch) {
      model = { ...model, ...patch };
      render();
    },
  };
}
