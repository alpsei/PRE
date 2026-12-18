// Folder tree for step 1: lazy folder tree, folder selection and the failsafe risk warnings for
// large unselected folders (CLAUDE.md rule 4). The wizard reads `selectedPaths()` / `unselectedRisks()`.
import { el, formatBytes, formatCount, riskBadge } from "./dom";
import { analyzeDirectory, getRiskThresholds, listDrives, listUserFolders } from "./ipc";
import type { DirectoryNode, RiskThresholds } from "./types";

type Section = "folders" | "drives" | "custom";

interface TreeNode {
  path: string;
  label: string;
  /** null until analyzed (drive roots are only analyzed on demand). */
  info: DirectoryNode | null;
  /** null until this node's own subfolders have been loaded. */
  children: TreeNode[] | null;
  depth: number;
  expanded: boolean;
  loading: boolean;
  error: string | null;
}

interface Amount {
  bytes: number;
  files: number;
}

export interface Risk extends Amount {
  path: string;
  label: string;
}

const roots: Record<Section, TreeNode[]> = { folders: [], drives: [], custom: [] };
/** Selected folders keyed by normalized path. Kept maximal: no entry lies inside another. */
const selected = new Map<string, Amount & { path: string }>();
let thresholds: RiskThresholds = { large_dir_bytes: 1 << 30, large_dir_files: 5000 };
let onChange: () => void = () => {};
const lists: Record<Section, HTMLElement> = { folders: el("ul", "tree"), drives: el("ul", "tree"), custom: el("ul", "tree") };
let banner: HTMLElement;
let customError: HTMLElement;

const norm = (p: string) => p.toLowerCase().replace(/[\\/]+$/, "");
const isWithin = (path: string, base: string) => {
  const p = norm(path);
  const b = norm(base);
  return p === b || p.startsWith(b + "\\");
};
const isCovered = (path: string) => [...selected.values()].some((s) => isWithin(path, s.path));
const isRisky = (a: Amount) => a.bytes >= thresholds.large_dir_bytes || a.files >= thresholds.large_dir_files;

export function selectedPaths(): string[] {
  return [...selected.values()].map((s) => s.path);
}

/** Data below `n` that will not be backed up. System-managed and unanalyzed folders count as zero. */
function unselected(n: TreeNode): Amount {
  if (!n.info || n.info.system_managed || isCovered(n.path)) return { bytes: 0, files: 0 };
  if (!n.children) {
    let { size_bytes: bytes, file_count: files } = n.info;
    for (const s of selected.values()) {
      if (isWithin(s.path, n.path)) {
        bytes -= s.bytes;
        files -= s.files;
      }
    }
    return { bytes: Math.max(0, bytes), files: Math.max(0, files) };
  }
  // Loose files directly in this folder, plus whatever each subfolder leaves behind.
  const total = { bytes: n.info.size_bytes, files: n.info.file_count };
  for (const c of n.children) {
    total.bytes -= c.info?.size_bytes ?? 0;
    total.files -= c.info?.file_count ?? 0;
  }
  total.bytes = Math.max(0, total.bytes);
  total.files = Math.max(0, total.files);
  for (const c of n.children) {
    const u = unselected(c);
    total.bytes += u.bytes;
    total.files += u.files;
  }
  return total;
}

/** Top-most analyzed folders whose unselected data crosses a threshold. */
export function unselectedRisks(): Risk[] {
  const found: Risk[] = [];
  const visit = (n: TreeNode) => {
    const u = unselected(n);
    if (isRisky(u)) {
      found.push({ path: n.path, label: n.label, ...u });
      return;
    }
    n.children?.forEach(visit);
  };
  Object.values(roots).flat().forEach(visit);
  // The same folder can be reachable from two roots (e.g. Documents and C:\ drive).
  return found.filter(
    (r, i) => !found.some((o, j) => j !== i && isWithin(r.path, o.path) && (norm(r.path) !== norm(o.path) || j < i)),
  );
}

export async function mountStorage(container: HTMLElement, changed: () => void) {
  onChange = changed;
  banner = el("div", "alert alert-caution");
  banner.hidden = true;

  const form = el("form", "field-row");
  const input = el("input", "field");
  input.placeholder = String.raw`D:\datasets`;
  input.setAttribute("aria-label", "Folder path");
  const add = el("button", "btn", "Add folder");
  form.append(input, add);
  form.addEventListener("submit", (e) => {
    e.preventDefault();
    void addCustom(input);
  });
  customError = el("p", "small");
  customError.style.color = "var(--damaged)";

  const drives = el("details");
  drives.append(el("summary", "hint", "Other drives"), el("p", "hint small", "A drive is analyzed when you open it; a full drive can take a while."), lists.drives);

  container.append(
    banner,
    el("h3", "group-title", "Your folders"),
    lists.folders,
    el("h3", "group-title", "Add a folder"),
    form,
    customError,
    lists.custom,
    drives,
  );

  thresholds = await getRiskThresholds();
  const [folders, driveList] = await Promise.all([listUserFolders(), listDrives()]);
  roots.folders = folders.filter((f) => f.exists).map((f) => newNode(f.path, f.label, null, 0));
  // Drives that did not answer in time can't be browsed (the walk would block); step 3 still lists
  // them with the reason.
  roots.drives = driveList.filter((d) => d.ready).map((d) => newNode(d.root, d.label ? `${d.root} ${d.label}` : d.root, null, 0));
  render();
  // User folders are measured up front so their warnings show without expanding anything.
  for (const n of roots.folders) {
    await load(n);
    render();
  }
}

function newNode(path: string, label: string, info: DirectoryNode | null, depth: number): TreeNode {
  return { path, label, info, children: null, depth, expanded: false, loading: false, error: null };
}

async function load(n: TreeNode) {
  n.loading = true;
  n.error = null;
  render();
  try {
    const info = await analyzeDirectory(n.path);
    n.info = info;
    n.children = info.children.map((c) => newNode(c.path, c.name, c, n.depth + 1));
    const sel = selected.get(norm(n.path));
    if (sel) {
      sel.bytes = info.size_bytes;
      sel.files = info.file_count;
    }
  } catch (err) {
    n.error = String(err);
    n.expanded = false;
  }
  n.loading = false;
}

async function toggleExpand(n: TreeNode) {
  n.expanded = !n.expanded;
  if (n.expanded && !n.children) await load(n);
  render();
}

function setSelected(n: TreeNode, on: boolean) {
  if (on) {
    for (const [key, s] of selected) if (isWithin(s.path, n.path)) selected.delete(key);
    selected.set(norm(n.path), { path: n.path, bytes: n.info?.size_bytes ?? 0, files: n.info?.file_count ?? 0 });
  } else {
    selected.delete(norm(n.path));
  }
  render();
}

function findNode(path: string): TreeNode | undefined {
  const walk = (list: TreeNode[]): TreeNode | undefined => {
    for (const n of list) {
      if (norm(n.path) === norm(path)) return n;
      const hit = n.children && walk(n.children);
      if (hit) return hit;
    }
    return undefined;
  };
  return walk(Object.values(roots).flat());
}

/** What happened to a folder a suggestion named. */
export type FolderResult = "selected" | "deselected" | "covered" | "unreadable";

/** Selects or deselects one folder by path (a suggestion the person approved). A folder that is not in
 * the tree is added like a typed-in one; one that lies inside a selected folder cannot be split off. */
export async function setFolderSelected(path: string, on: boolean): Promise<FolderResult> {
  let n = findNode(path);
  if (!n) {
    if (!on) return "deselected";
    n = newNode(path, path, null, 0);
    roots.custom.push(n);
    await load(n);
    if (n.error) {
      roots.custom = roots.custom.filter((r) => r !== n);
      render();
      return "unreadable";
    }
  }
  if (!on && !selected.has(norm(path)) && isCovered(path)) return "covered";
  setSelected(n, on);
  onChange();
  return on ? "selected" : "deselected";
}

async function addCustom(input: HTMLInputElement) {
  const path = input.value.trim();
  if (!path) return;
  if (Object.values(roots).flat().some((r) => norm(r.path) === norm(path))) {
    input.value = "";
    return;
  }
  const n = newNode(path, path, null, 0);
  roots.custom.push(n);
  input.value = "";
  await load(n);
  if (n.error) roots.custom = roots.custom.filter((r) => r !== n);
  else setSelected(n, true); // a folder you typed in is a folder you want
  customError.textContent = n.error ?? "";
  render();
}

function render() {
  for (const section of Object.keys(roots) as Section[]) {
    const rows: HTMLElement[] = [];
    const walk = (n: TreeNode) => {
      rows.push(row(n));
      if (n.expanded) n.children?.forEach(walk);
    };
    roots[section].forEach(walk);
    lists[section].replaceChildren(...rows);
  }
  renderBanner();
  onChange();
}

function row(n: TreeNode): HTMLElement {
  const li = el("li", "tree-row");
  li.style.paddingLeft = `${6 + n.depth * 20}px`;

  const canExpand = !n.info || n.info.has_subdirs;
  const caret = el("button", "caret", canExpand ? (n.expanded ? "▾" : "▸") : "");
  caret.type = "button";
  caret.disabled = !canExpand || n.loading;
  caret.setAttribute("aria-label", `${n.expanded ? "Collapse" : "Expand"} ${n.label}`);
  caret.addEventListener("click", () => void toggleExpand(n));

  const own = selected.has(norm(n.path));
  const covered = isCovered(n.path);
  const box = el("input");
  box.type = "checkbox";
  box.checked = covered;
  box.disabled = covered && !own; // included through a selected parent
  box.title = box.disabled ? "Included because a parent folder is selected" : "";
  box.setAttribute("aria-label", `Back up ${n.label}`);
  box.addEventListener("change", () => setSelected(n, box.checked));

  const name = el("span", "tree-name", n.label);
  name.title = n.path;
  li.append(caret, box, name);
  if (n.info?.system_managed) li.append(el("span", "tree-meta", "system"));

  const meta = n.loading
    ? "analyzing…"
    : n.info
      ? `${formatBytes(n.info.size_bytes)}, ${formatCount(n.info.file_count)} files`
      : "not analyzed";
  li.append(el("span", "tree-meta", meta));
  if (n.info && n.info.skipped_entries > 0) li.append(el("span", "tree-meta", `${formatCount(n.info.skipped_entries)} unreadable`));

  const u = unselected(n);
  if (isRisky(u)) li.append(riskBadge(`${formatBytes(u.bytes)}, ${formatCount(u.files)} files left out`));
  if (n.error) {
    const err = el("span", "tree-meta", n.error);
    err.style.color = "var(--damaged)";
    li.append(err);
  }
  return li;
}

function renderBanner() {
  const risks = unselectedRisks();
  banner.hidden = risks.length === 0;
  if (!risks.length) return;
  const list = el("ul", "row-lines");
  for (const r of risks) {
    const item = el("li");
    item.append(el("span", "mono", r.path), el("span", "", `${formatBytes(r.bytes)}, ${formatCount(r.files)} files`));
    list.append(item);
  }
  banner.replaceChildren(
    el("h3", "", `${risks.length} folder${risks.length === 1 ? "" : "s"} with a lot of data that will be lost`),
    el("p", "", "These are not selected, and a clean install can delete them. Select a folder to keep it, or confirm in step 3 that you want to leave it behind."),
    list,
  );
}
