// Small DOM helpers shared by the steps. Text is always set via textContent (no HTML injection).

export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className = "",
  text = "",
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  node.className = className;
  node.textContent = text;
  return node;
}

export function $<T extends HTMLElement = HTMLElement>(selector: string, root: ParentNode = document): T {
  const node = root.querySelector<T>(selector);
  if (!node) throw new Error(`missing element ${selector}`);
  return node;
}

/** `<button>` with a class and a click handler. */
export function button(label: string, className: string, onClick: () => void): HTMLButtonElement {
  const b = el("button", className, label);
  b.type = "button";
  b.addEventListener("click", onClick);
  return b;
}

export function formatBytes(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value.toFixed(unit === 0 || value >= 100 ? 0 : 1)} ${units[unit]}`;
}

/** Mirrors storage::is_fat_family: FAT12/16/32 cannot hold 4 GiB files; exFAT and NTFS can. */
export const isFatFamily = (fs: string | null | undefined) => /^fat(12|16|32)?$/i.test((fs ?? "").trim());

export const formatCount = (n: number) => n.toLocaleString("en-US");

/** `12.4 MB/s` */
export const formatRate = (bytesPerSecond: number) => `${formatBytes(bytesPerSecond)}/s`;

/** `about 2 min left`, `under a minute left`. */
export function formatEta(seconds: number): string {
  if (seconds < 60) return "under a minute left";
  const minutes = Math.round(seconds / 60);
  if (minutes < 90) return `about ${minutes} min left`;
  return `about ${(minutes / 60).toFixed(1)} h left`;
}

/** A small label pill. `tone` picks the colour: ok, caution, bad, quiet. */
export function pill(text: string, tone: "ok" | "caution" | "bad" | "quiet", title = ""): HTMLElement {
  const node = el("span", `pill pill-${tone}`, text);
  if (title) node.title = title;
  return node;
}

/** Large unselected folders (CLAUDE.md failsafe rule). */
export const riskBadge = (text: string) => pill(text, "caution", "Not selected, and large enough that losing it would hurt");

/** Switch built on a real checkbox, so keyboard and screen readers work. */
export function toggle(label: string, checked: boolean, onChange: (on: boolean) => void, hint = ""): HTMLLabelElement {
  const wrap = el("label", "toggle");
  const input = el("input");
  input.type = "checkbox";
  input.checked = checked;
  input.addEventListener("change", () => onChange(input.checked));
  const text = el("span", "toggle-text");
  text.append(el("span", "toggle-label", label));
  if (hint) text.append(el("span", "toggle-hint", hint));
  wrap.append(input, el("span", "toggle-track"), text);
  return wrap;
}

export function debounce<A extends unknown[]>(fn: (...args: A) => void, ms: number): (...args: A) => void {
  let timer: number | undefined;
  return (...args) => {
    window.clearTimeout(timer);
    timer = window.setTimeout(() => fn(...args), ms);
  };
}
