// A tiny DOM, just enough for dom.ts / apps.ts / step4.ts / manual.ts: elements, text, children, events.
type Listener = (e: { target: FakeEl }) => void;

export class FakeEl {
  className = "";
  children: (FakeEl | string)[] = [];
  attrs: Record<string, string> = {};
  listeners: Record<string, Listener[]> = {};
  text = "";
  checked = false;
  value = "";
  type = "";
  placeholder = "";
  title = "";
  hidden = false;
  style: Record<string, string> = {};
  disabled = false;
  tag: string;
  constructor(tag: string) {
    this.tag = tag;
  }

  get textContent(): string {
    return this.text + this.children.map((c) => (typeof c === "string" ? c : c.textContent)).join("");
  }
  set textContent(v: string) {
    this.children = [];
    this.text = String(v);
  }
  append(...nodes: (FakeEl | string)[]) {
    this.children.push(...nodes);
  }
  replaceChildren(...nodes: (FakeEl | string)[]) {
    this.children = nodes;
    this.text = "";
  }
  setAttribute(k: string, v: string) {
    this.attrs[k] = v;
  }
  getAttribute(k: string) {
    return this.attrs[k] ?? null;
  }
  addEventListener(type: string, fn: Listener) {
    (this.listeners[type] ??= []).push(fn);
  }
  fire(type: string) {
    for (const fn of this.listeners[type] ?? []) fn({ target: this });
  }
  /** Like a user: toggles a checkbox, then fires `change` and `click`. */
  click() {
    if (this.type === "checkbox") this.checked = !this.checked;
    this.fire("change");
    this.fire("click");
  }
  /** Like a user typing and leaving the field. */
  enter(value: string) {
    this.value = value;
    this.fire("input");
    this.fire("change");
  }
  classes() {
    return this.className.split(/\s+/).filter(Boolean);
  }
  all(): FakeEl[] {
    return this.children.flatMap((c) => (typeof c === "string" ? [] : [c, ...c.all()]));
  }
  find(pred: (e: FakeEl) => boolean): FakeEl | undefined {
    return this.all().find(pred);
  }
  byClass(cls: string): FakeEl[] {
    return this.all().filter((e) => e.classes().includes(cls));
  }
  querySelector(sel: string): FakeEl | null {
    const m = /^(\w+)?(?:\.([\w-]+))?$/.exec(sel);
    if (!m) return null;
    return this.find((e) => (!m[1] || e.tag === m[1]) && (!m[2] || e.classes().includes(m[2]))) ?? null;
  }
}

export function installFakeDom() {
  (globalThis as unknown as { document: unknown }).document = { createElement: (tag: string) => new FakeEl(tag) };
  (globalThis as unknown as { __stub: unknown }).__stub = { apps: [], report: null, calls: [] };
}

export const flush = () => new Promise<void>((r) => setTimeout(r, 0));
