// Wizard shell: the rail (steps and bundle gauge) and the page of the current step.
import { el } from "./dom";
import { createGauge, type Gauge } from "./gauge";
import { previewMode } from "./ipc";
import { createStep1 } from "./step1";
import { createStep2 } from "./step2";
import { createStep3 } from "./step3";
import { createStep4 } from "./step4";

export interface Step {
  title: string;
  sub: string;
  page: HTMLElement;
  /** Runs every time the step is opened. */
  onShow?: () => void;
}

export interface Ctx {
  go(step: number): void;
  markDone(step: number): void;
  gauge: Gauge;
}

export interface Wizard {
  go(step: number): void;
}

export function mountWizard(root: HTMLElement): Wizard {
  const gauge = createGauge();
  const done = new Set<number>();
  let current = 0;

  const ctx: Ctx = {
    go: (n) => show(n),
    markDone(n) {
      done.add(n);
      paintRail();
    },
    gauge,
  };
  const steps: Step[] = [createStep1(ctx), createStep2(ctx), createStep3(ctx), createStep4(ctx)];

  const rail = el("nav", "rail");
  rail.setAttribute("aria-label", "Steps");
  const brand = el("div", "brand", "PRE");
  brand.append(el("small", "", "Post-format recovery"));
  const list = el("ol", "steps");
  const links = steps.map((s, i) => {
    const li = el("li");
    const b = el("button", "step-link");
    b.type = "button";
    b.append(el("span", "step-no", String(i + 1)), el("span", "step-title", s.title), el("span", "step-sub", s.sub));
    b.addEventListener("click", () => show(i));
    li.append(b);
    list.append(li);
    return b;
  });
  rail.append(brand, list, gauge.el);

  const main = el("main", "main");
  steps.forEach((s) => {
    s.page.hidden = true;
    main.append(s.page);
  });

  const app = el("div", "app");
  app.append(rail, main);
  if (previewMode) {
    root.append(el("div", "preview-banner", "Preview with sample data. Nothing here touches this computer."));
  }
  root.append(app);

  function paintRail() {
    links.forEach((b, i) => {
      if (i === current) b.setAttribute("aria-current", "step");
      else b.removeAttribute("aria-current");
      b.classList.toggle("is-done", done.has(i));
      if (done.has(i) && i !== current) b.querySelector(".step-no")!.textContent = "✓";
      else b.querySelector(".step-no")!.textContent = String(i + 1);
    });
  }

  function show(n: number) {
    current = Math.max(0, Math.min(steps.length - 1, n));
    steps.forEach((s, i) => (s.page.hidden = i !== current));
    paintRail();
    steps[current].onShow?.();
    main.scrollTo?.({ top: 0 });
    window.scrollTo({ top: 0 });
  }

  // Step numbers in `Ctx` are 0-based internally; the labels count from 1.
  show(0);
  return { go: (n) => show(n - 1) };
}
