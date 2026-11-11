// User Data & Storage Tree tab: lazy folder tree, folder selection and the failsafe
// risk warnings for large unselected folders (CLAUDE.md rule 4).
import { $, el, formatBytes, formatCount, riskBadge } from "./dom";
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
let thresholds: RiskThresholds;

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

export async function initStorage() {
  thresholds = await getRiskThresholds();
  $("#risk-threshold-note").textContent =
    `Folders are flagged when ${formatBytes(thresholds.large_dir_bytes)} or ${formatCount(thresholds.large_dir_files)} files inside them are not selected.`;
  $("#custom-folder-form").addEventListener("submit", (e) => {
    e.preventDefault();
    void addCustom();
  });

  const [folders, drives] = await Promise.all([listUserFolders(), listDrives()]);
  roots.folders = folders.filter((f) => f.exists).map((f) => newNode(f.path, f.label, null, 0));
  // Drives that did not answer in time can't be browsed (the walk would block); the Backup tab
  // still lists them with the reason.
  roots.drives = drives
    .filter((d) => d.ready)
    .map((d) => newNode(d.root, d.label ? `${d.root} ${d.label}` : d.root, null, 0));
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

async function addCustom() {
  const input = $<HTMLInputElement>("#custom-folder-path");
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
  $("#custom-folder-error").textContent = n.error ?? "";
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
    $(`#tree-${section}`).replaceChildren(...rows);
  }
  renderBanner();
}

function row(n: TreeNode): HTMLElement {
  const li = el("li", "flex items-center gap-2 py-1.5 pr-3 text-sm hover:bg-slate-900/60");
  li.style.paddingLeft = `${12 + n.depth * 20}px`;

  const canExpand = !n.info || n.info.has_subdirs;
  const caret = el("button", "w-5 shrink-0 text-slate-400 disabled:opacity-30", canExpand ? (n.expanded ? "▾" : "▸") : "");
  caret.disabled = !canExpand || n.loading;
  caret.addEventListener("click", () => void toggleExpand(n));

  const own = selected.has(norm(n.path));
  const covered = isCovered(n.path);
  const box = el("input", "accent-sky-500");
  box.type = "checkbox";
  box.checked = covered;
  box.disabled = covered && !own; // included through a selected parent
  box.title = box.disabled ? "Included because a parent folder is selected" : "";
  box.addEventListener("change", () => setSelected(n, box.checked));

  const name = el("span", "min-w-0 flex-1 truncate", n.label);
  name.title = n.path;
  li.append(caret, box, name);
  if (n.info?.system_managed) li.append(el("span", "text-xs text-slate-500", "system"));

  const meta = n.loading
    ? "analyzing…"
    : n.info
      ? `${formatBytes(n.info.size_bytes)} · ${formatCount(n.info.file_count)} files`
      : "not analyzed";
  li.append(el("span", "shrink-0 text-xs text-slate-400", meta));
  if (n.info && n.info.skipped_entries > 0) {
    li.append(el("span", "shrink-0 text-xs text-slate-500", `${formatCount(n.info.skipped_entries)} unreadable`));
  }

  const u = unselected(n);
  if (isRisky(u)) li.append(riskBadge(`${formatBytes(u.bytes)} · ${formatCount(u.files)} files not selected`));
  if (n.error) li.append(el("span", "shrink-0 text-xs text-red-400", n.error));
  return li;
}

function renderBanner() {
  const banner = $("#storage-risk-banner");
  const risks = unselectedRisks();
  banner.classList.toggle("hidden", risks.length === 0);
  if (!risks.length) return;
  const list = el("ul", "mt-2 space-y-1");
  for (const r of risks) {
    const item = el("li", "flex justify-between gap-4 font-mono text-xs");
    item.append(
      el("span", "truncate", r.path),
      el("span", "shrink-0", `${formatBytes(r.bytes)} · ${formatCount(r.files)} files`),
    );
    list.append(item);
  }
  banner.replaceChildren(
    el("p", "font-medium", `⚠ ${risks.length} folder(s) contain large amounts of data that will NOT be backed up:`),
    list,
  );
}
