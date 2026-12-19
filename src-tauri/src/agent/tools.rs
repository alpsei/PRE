//! The agent's tools: a fixed whitelist, all read-only (ADL-0017).
//!
//! There is deliberately no tool that runs a command, writes a file or installs anything. The two
//! `propose_*` tools only *record* a suggestion, which the person approves in the window. Every
//! path that arrives in a tool call goes through `safety_guard` first, and everything the model
//! sends is untrusted: bad JSON, wrong types, unknown tools and over-long values come back to it
//! as an `{"error": ...}` result, never as a panic.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::llm::{clip, ToolSpec};
use crate::linux_scan::ConfigRoot;
use crate::models::InstalledApp;
use crate::pkgsource::{is_safe_direct_url, is_safe_silent_args};

// ---- What the tools need from the system ------------------------------------------------------

pub struct ScanData {
    pub windows: bool,
    pub apps: Vec<InstalledApp>,
    pub roots: Vec<ConfigRoot>,
    /// The person's own folders (Documents, Pictures, ...): (label, path).
    pub user_folders: Vec<(String, String)>,
}

pub struct FolderInfo {
    pub size_bytes: u64,
    pub file_count: u64,
    pub skipped_entries: u64,
    /// Immediate subfolders, largest first: (name, bytes, files).
    pub children: Vec<(String, u64, u64)>,
}

/// The only way the tools reach the machine. The real one is [`super::SystemHost`]; tests use a fake.
pub trait Host {
    /// Whether this computer runs Windows (decides which package managers a fix may name).
    fn windows(&self) -> bool;
    fn scan(&self) -> Result<ScanData, String>;
    fn folder(&self, path: &str) -> Result<FolderInfo, String>;
    /// `safety_guard::check`, with the reason as text.
    fn check(&self, path: &Path) -> Result<(), String>;
}

// ---- Failures in, proposals out ---------------------------------------------------------------

/// One failed item of a restore (a file group, a registry entry, a package, an extension).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Failure {
    pub area: String,
    pub label: String,
    pub detail: String,
}

/// An app the restore could not install by itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ManualEntry {
    pub name: String,
    pub reason: String,
    pub hint: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RestoreIssues {
    pub failures: Vec<Failure>,
    pub manual: Vec<ManualEntry>,
}

impl RestoreIssues {
    pub fn is_empty(&self) -> bool {
        self.failures.is_empty() && self.manual.is_empty()
    }
    fn names(&self) -> Vec<&str> {
        self.failures.iter().map(|f| f.label.as_str()).chain(self.manual.iter().map(|m| m.name.as_str())).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pick {
    /// `app` or `folder`.
    pub kind: String,
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BackupProposal {
    pub include: Vec<Pick>,
    pub exclude: Vec<Pick>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FixProposal {
    pub item: String,
    /// `use_manager`, `portable`, `direct_url` or `manual`.
    pub action: String,
    pub manager: Option<String>,
    pub url: Option<String>,
    pub silent_args: Option<String>,
    pub steps: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    SuggestBackup,
    Diagnose,
}

const BACKUP_TOOLS: &[&str] = &["scan_summary", "inspect_folder_sizes", "check_path_safety", "propose_backup_plan"];
const DIAGNOSE_TOOLS: &[&str] = &["get_restore_failures", "check_path_safety", "propose_restore_fix"];

impl Task {
    fn allowed(self) -> &'static [&'static str] {
        match self {
            Task::SuggestBackup => BACKUP_TOOLS,
            Task::Diagnose => DIAGNOSE_TOOLS,
        }
    }
}

// ---- Limits -----------------------------------------------------------------------------------

const MAX_APPS_SHOWN: usize = 200;
const DEFAULT_APPS_SHOWN: usize = 120;
const MAX_FOLDERS: usize = 8;
const MAX_PICKS: usize = 60;
const MAX_REASON: usize = 300;
const MAX_ITEMS_SHOWN: usize = 40;
const MAX_RESULT_CHARS: usize = 24_000;

/// Folder names that are usually disposable weight (caches, build output, temp files).
const BLOAT: &[&str] = &[
    "node_modules", ".cache", "cache", "caches", "temp", "tmp", ".tmp", "target", ".gradle", ".npm", "__pycache__", ".venv", "venv",
    ".m2", "gpucache", "code cache", "cachedata", "shadercache", ".thumbnails", ".trash", "$recycle.bin", "crashpad",
];

const WINDOWS_MANAGERS: &[&str] = &["winget", "scoop", "choco"];
const LINUX_MANAGERS: &[&str] = &["apt", "dnf", "pacman", "flatpak", "snap"];

pub fn human(bytes: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let (mut v, mut i) = (bytes as f64, 0);
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", U[i]) }
}

// ---- Tool definitions -------------------------------------------------------------------------

struct Def {
    name: &'static str,
    description: &'static str,
    parameters: fn() -> Value,
    /// Shown to the model when its arguments were wrong.
    example: &'static str,
}

fn pick_schema() -> Value {
    json!({"type": "array", "items": {"type": "object", "required": ["kind", "name", "reason"], "properties": {
        "kind": {"type": "string", "enum": ["app", "folder"]},
        "name": {"type": "string", "description": "App name exactly as in scan_summary, or an absolute folder path"},
        "reason": {"type": "string"}}}})
}

const DEFS: &[Def] = &[
    Def {
        name: "scan_summary",
        description: "Summarize the installed apps (with how each is reinstalled) and the settings locations found on this computer.",
        parameters: || json!({"type": "object", "properties": {"limit": {"type": "integer", "description": "Most apps to list (default 120)"}}}),
        example: r#"{"limit": 100}"#,
    },
    Def {
        name: "inspect_folder_sizes",
        description: "Measure folders and point out bulky ones such as node_modules, .cache or Temp. Read-only.",
        parameters: || json!({"type": "object", "required": ["paths"], "properties": {"paths": {"type": "array", "items": {"type": "string"}, "description": "Absolute folder paths, at most 8"}}}),
        example: r#"{"paths": ["/home/me/Documents"]}"#,
    },
    Def {
        name: "get_restore_failures",
        description: "List the items of the last restore that failed, and the apps that must be installed by hand, with their error messages.",
        parameters: || json!({"type": "object", "properties": {}}),
        example: "{}",
    },
    Def {
        name: "check_path_safety",
        description: "Check whether a path may be backed up or restored. Boot, mount and kernel paths are refused.",
        parameters: || json!({"type": "object", "required": ["path"], "properties": {"path": {"type": "string"}}}),
        example: r#"{"path": "/home/me/.config"}"#,
    },
    Def {
        name: "propose_backup_plan",
        description: "Record the final backup suggestion: what to include and what to leave out, each with a reason. Changes nothing on disk; the person approves it. Calling it again replaces the earlier suggestion.",
        parameters: || json!({"type": "object", "required": ["include", "exclude"], "properties": {"include": pick_schema(), "exclude": pick_schema(), "summary": {"type": "string"}}}),
        example: r#"{"include": [{"kind": "app", "name": "Git", "reason": "settings matter"}], "exclude": [{"kind": "folder", "name": "/home/me/.cache", "reason": "regenerated"}], "summary": "short"}"#,
    },
    Def {
        name: "propose_restore_fix",
        description: "Record a way to fix one failed or manual item: another package manager, a portable copy, a direct installer link, or manual steps. Does not install anything.",
        parameters: || {
            json!({"type": "object", "required": ["item", "action", "reason"], "properties": {
                "item": {"type": "string", "description": "The item name exactly as get_restore_failures shows it"},
                "action": {"type": "string", "enum": ["use_manager", "portable", "direct_url", "manual"]},
                "manager": {"type": "string", "description": "For use_manager: winget, scoop, choco, apt, dnf, pacman, flatpak or snap"},
                "url": {"type": "string", "description": "For direct_url: an https link to a .exe or .msi"},
                "silent_args": {"type": "string"},
                "steps": {"type": "string", "description": "For manual: what the person should do"},
                "reason": {"type": "string"}}})
        },
        example: r#"{"item": "Notepad++", "action": "use_manager", "manager": "scoop", "reason": "not on winget"}"#,
    },
];

pub fn specs(task: Task) -> Vec<ToolSpec> {
    DEFS.iter()
        .filter(|d| task.allowed().contains(&d.name))
        .map(|d| ToolSpec { name: d.name, description: d.description, parameters: (d.parameters)() })
        .collect()
}

// ---- The toolbox ------------------------------------------------------------------------------

pub struct Toolbox<'a> {
    host: &'a dyn Host,
    task: Task,
    issues: RestoreIssues,
    scan: RefCell<Option<Rc<ScanData>>>,
    backup: RefCell<Option<BackupProposal>>,
    fixes: RefCell<Vec<FixProposal>>,
}

type ToolResult = Result<Value, String>;

fn err(msg: impl Into<String>) -> Value {
    json!({"error": msg.into()})
}

impl<'a> Toolbox<'a> {
    pub fn new(host: &'a dyn Host, task: Task, issues: RestoreIssues) -> Self {
        Self { host, task, issues, scan: RefCell::default(), backup: RefCell::default(), fixes: RefCell::default() }
    }

    pub fn backup_proposal(&self) -> Option<BackupProposal> {
        self.backup.borrow().clone()
    }
    pub fn fix_proposals(&self) -> Vec<FixProposal> {
        self.fixes.borrow().clone()
    }

    /// Runs one tool call. Always returns JSON text for the model, even when the call was invalid.
    pub fn run(&self, name: &str, arguments: &str) -> String {
        let value = match self.dispatch(name, arguments) {
            Ok(v) => v,
            Err(e) => err(e),
        };
        let text = value.to_string();
        if text.chars().count() > MAX_RESULT_CHARS {
            return err("the result was too large to return; ask for less").to_string();
        }
        text
    }

    fn dispatch(&self, name: &str, arguments: &str) -> ToolResult {
        let Some(def) = DEFS.iter().find(|d| d.name == name && self.task.allowed().contains(&d.name)) else {
            let tools = self.task.allowed().join(", ");
            return Err(format!("unknown tool {:?}. The tools you can call are: {tools}", clip(name, 60)));
        };
        let args = parse_args(arguments).map_err(|e| format!("{e}. Send a JSON object, for example {}", def.example))?;
        let result = match name {
            "scan_summary" => self.scan_summary(&args),
            "inspect_folder_sizes" => self.inspect_folder_sizes(&args),
            "get_restore_failures" => Ok(self.get_restore_failures()),
            "check_path_safety" => self.check_path_safety(&args),
            "propose_backup_plan" => self.propose_backup_plan(&args),
            "propose_restore_fix" => self.propose_restore_fix(&args),
            _ => Err("not implemented".into()),
        };
        result.map_err(|e| format!("{e}. Example arguments: {}", def.example))
    }

    fn scan(&self) -> Result<Rc<ScanData>, String> {
        if let Some(s) = self.scan.borrow().as_ref() {
            return Ok(s.clone());
        }
        let data = Rc::new(self.host.scan()?);
        *self.scan.borrow_mut() = Some(data.clone());
        Ok(data)
    }

    /// The safety guard, then "does it look like a real absolute path".
    fn vet_path(&self, raw: &str) -> Result<(), String> {
        let p = raw.trim();
        if p.is_empty() || p.len() > 1024 || p.contains('\0') {
            return Err("the path is empty, too long or contains a NUL character".into());
        }
        self.host.check(Path::new(p))?;
        let absolute = p.starts_with('/') || p.starts_with('\\') || p.as_bytes().get(1) == Some(&b':');
        if !absolute {
            return Err(format!("{p:?} is not an absolute path"));
        }
        Ok(())
    }

    fn scan_summary(&self, a: &Map<String, Value>) -> ToolResult {
        let limit = opt_uint(a, "limit")?.map(|n| n as usize).unwrap_or(DEFAULT_APPS_SHOWN).clamp(1, MAX_APPS_SHOWN);
        let scan = self.scan()?;
        let source = |app: &InstalledApp| serde_json::to_value(app.install_source).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        let apps: Vec<Value> = scan
            .apps
            .iter()
            .take(limit)
            .map(|app| {
                let config: Vec<&str> = app
                    .profile_paths
                    .iter()
                    .filter(|p| p.exists)
                    .filter_map(|p| p.resolved.as_deref())
                    .filter(|p| self.host.check(Path::new(p)).is_ok())
                    .take(2)
                    .collect();
                let mut v = json!({"name": app.name, "source": source(app)});
                if let Some(id) = app.package_id.as_ref().or(app.winget_id.as_ref()) {
                    v["package"] = json!(id);
                }
                if let Some(ver) = &app.version {
                    v["version"] = json!(clip(ver, 40));
                }
                if !config.is_empty() {
                    v["config_paths"] = json!(config);
                }
                v
            })
            .collect();
        let roots: Vec<Value> = scan
            .roots
            .iter()
            .filter(|r| self.host.check(&r.path).is_ok())
            .take(60)
            .map(|r| json!({"label": r.label, "path": r.path.to_string_lossy()}))
            .collect();
        let user_folders: Vec<Value> = scan
            .user_folders
            .iter()
            .filter(|(_, p)| self.host.check(Path::new(p)).is_ok())
            .map(|(label, path)| json!({"label": label, "path": path}))
            .collect();
        Ok(json!({
            "os": if scan.windows { "windows" } else { "linux" },
            "user_folders": user_folders,
            "app_count": scan.apps.len(),
            "shown": apps.len(),
            "apps": apps,
            "settings_locations": roots,
        }))
    }

    fn inspect_folder_sizes(&self, a: &Map<String, Value>) -> ToolResult {
        let paths = str_list(a, "paths", MAX_FOLDERS)?;
        let mut out = Vec::new();
        for p in paths {
            // Refused paths are answered, never measured.
            if let Err(e) = self.vet_path(&p) {
                out.push(json!({"path": p, "error": e}));
                continue;
            }
            match self.host.folder(p.trim()) {
                Ok(info) => {
                    let row = |(n, b, f): &(String, u64, u64)| json!({"name": n, "size_bytes": b, "size": human(*b), "files": f});
                    let bloat: Vec<Value> = info.children.iter().filter(|c| BLOAT.contains(&c.0.to_lowercase().as_str())).map(row).collect();
                    out.push(json!({
                        "path": p.trim(),
                        "size_bytes": info.size_bytes,
                        "size": human(info.size_bytes),
                        "file_count": info.file_count,
                        "unreadable_entries": info.skipped_entries,
                        "largest_subfolders": info.children.iter().take(8).map(row).collect::<Vec<_>>(),
                        "bulky_cache_like_subfolders": bloat,
                    }));
                }
                Err(e) => out.push(json!({"path": p, "error": clip(&e, 200)})),
            }
        }
        Ok(json!({"folders": out}))
    }

    fn get_restore_failures(&self) -> Value {
        let failed: Vec<Value> = self
            .issues
            .failures
            .iter()
            .take(MAX_ITEMS_SHOWN)
            .map(|f| json!({"item": f.label, "area": f.area, "error": clip(&f.detail, 500)}))
            .collect();
        let manual: Vec<Value> = self
            .issues
            .manual
            .iter()
            .take(MAX_ITEMS_SHOWN)
            .map(|m| json!({"item": m.name, "reason": clip(&m.reason, 300), "tried": clip(&m.hint, 300)}))
            .collect();
        json!({"failed_count": self.issues.failures.len(), "manual_count": self.issues.manual.len(), "failed": failed, "manual": manual})
    }

    fn check_path_safety(&self, a: &Map<String, Value>) -> ToolResult {
        let path = req_str(a, "path", 1024)?;
        Ok(match self.vet_path(&path) {
            Ok(()) => json!({"path": path, "safe": true}),
            Err(reason) => json!({"path": path, "safe": false, "reason": reason}),
        })
    }

    fn propose_backup_plan(&self, a: &Map<String, Value>) -> ToolResult {
        let scan = self.scan()?;
        let mut rejected = Vec::new();
        let mut take = |key: &str, other: &[Pick]| -> Result<Vec<Pick>, String> {
            let mut picks: Vec<Pick> = Vec::new();
            for (i, v) in a.get(key).and_then(Value::as_array).ok_or_else(|| format!("{key:?} must be a list"))?.iter().enumerate() {
                if i >= MAX_PICKS {
                    rejected.push(json!({"item": format!("{key}[{i}]"), "error": format!("more than {MAX_PICKS} entries; the rest were ignored")}));
                    break;
                }
                let Some(o) = v.as_object() else {
                    rejected.push(json!({"item": format!("{key}[{i}]"), "error": "must be an object with kind, name and reason"}));
                    continue;
                };
                let (kind, name) = match (req_str(o, "kind", 20), req_str(o, "name", 1024)) {
                    (Ok(k), Ok(n)) => (k.to_lowercase(), n),
                    (Err(e), _) | (_, Err(e)) => {
                        rejected.push(json!({"item": format!("{key}[{i}]"), "error": e}));
                        continue;
                    }
                };
                let reason = clip(opt_str(o, "reason", 4000).ok().flatten().unwrap_or_default().trim(), MAX_REASON);
                let verdict: Result<String, String> = match kind.as_str() {
                    "app" => scan
                        .apps
                        .iter()
                        .find(|app| app.name.eq_ignore_ascii_case(name.trim()))
                        .map(|app| app.name.clone())
                        .ok_or_else(|| "no scanned app has this name; use the names from scan_summary".to_string()),
                    "folder" => self.vet_path(&name).map(|()| name.trim().to_string()),
                    _ => Err("kind must be \"app\" or \"folder\"".to_string()),
                };
                match verdict {
                    Ok(n) if picks.iter().chain(other).any(|p| p.kind == kind && p.name.eq_ignore_ascii_case(&n)) => {
                        rejected.push(json!({"item": n, "error": "already listed"}));
                    }
                    Ok(n) => picks.push(Pick { kind, name: n, reason }),
                    Err(e) => rejected.push(json!({"item": name, "error": e})),
                }
            }
            Ok(picks)
        };
        let include = take("include", &[])?;
        let exclude = take("exclude", &include)?;
        let summary = clip(opt_str(a, "summary", 4000)?.unwrap_or_default().trim(), 600);
        if include.is_empty() && exclude.is_empty() {
            // Not a proposal: say why every entry fell out so the model can retry with the exact names.
            let why = rejected
                .iter()
                .take(12)
                .map(|r| format!("{}: {}", clip(r["item"].as_str().unwrap_or("?"), 80), clip(r["error"].as_str().unwrap_or("rejected"), 160)))
                .collect::<Vec<_>>()
                .join("; ");
            let why = if why.is_empty() { "both lists were empty".to_string() } else { why };
            return Err(format!("nothing was recorded: no entry in include or exclude was valid ({why}). Use the exact app names and folder paths from scan_summary, then call propose_backup_plan again."));
        }
        let counts = json!({"include": include.len(), "exclude": exclude.len()});
        *self.backup.borrow_mut() = Some(BackupProposal { include, exclude, summary });
        Ok(json!({"recorded": counts, "rejected": rejected, "note": "Nothing was changed. The person decides whether to apply this."}))
    }

    fn propose_restore_fix(&self, a: &Map<String, Value>) -> ToolResult {
        let item = req_str(a, "item", 300)?;
        let known = self.issues.names();
        let Some(canonical) = known.iter().find(|n| n.eq_ignore_ascii_case(item.trim())) else {
            let shown: Vec<&str> = known.iter().take(10).copied().collect();
            return Err(format!("{:?} is not one of the items to fix. Items: {shown:?}", clip(&item, 80)));
        };
        let action = req_str(a, "action", 30)?.to_lowercase();
        let reason = clip(opt_str(a, "reason", 4000)?.unwrap_or_default().trim(), MAX_REASON);
        let windows = self.host.windows();
        let mut fix = FixProposal { item: canonical.to_string(), action: action.clone(), manager: None, url: None, silent_args: None, steps: None, reason };
        match action.as_str() {
            "use_manager" => {
                let m = req_str(a, "manager", 20)?.to_lowercase();
                let allowed = if windows { WINDOWS_MANAGERS } else { LINUX_MANAGERS };
                if !allowed.contains(&m.as_str()) {
                    return Err(format!("manager must be one of {allowed:?} on this system"));
                }
                fix.manager = Some(m);
            }
            "portable" => {}
            "direct_url" => {
                let url = req_str(a, "url", 2048)?;
                if !is_safe_direct_url(url.trim()) {
                    return Err("url must be an https:// link to a .exe or .msi file".into());
                }
                if let Some(args) = opt_str(a, "silent_args", 400)?.filter(|s| !s.trim().is_empty()) {
                    if !is_safe_silent_args(args.trim()) {
                        return Err("silent_args may only contain letters, digits, spaces and / - _ = . , :".into());
                    }
                    fix.silent_args = Some(args.trim().to_string());
                }
                fix.url = Some(url.trim().to_string());
            }
            "manual" => fix.steps = Some(clip(req_str(a, "steps", 4000)?.trim(), 500)),
            _ => return Err("action must be one of use_manager, portable, direct_url, manual".into()),
        }
        let mut fixes = self.fixes.borrow_mut();
        fixes.retain(|f| !f.item.eq_ignore_ascii_case(&fix.item));
        let name = fix.item.clone();
        fixes.push(fix);
        Ok(json!({"recorded": name, "proposals_so_far": fixes.len(), "note": "Nothing was installed. The person decides whether to follow this."}))
    }
}

// ---- Argument helpers (the model's JSON is never trusted) -------------------------------------

fn parse_args(text: &str) -> Result<Map<String, Value>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str::<Value>(t) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(Value::Null) => Ok(Map::new()),
        Ok(_) => Err("the arguments must be a JSON object".into()),
        Err(e) => Err(format!("the arguments are not valid JSON ({e})")),
    }
}

fn req_str(m: &Map<String, Value>, key: &str, max: usize) -> Result<String, String> {
    opt_str(m, key, max)?.filter(|s| !s.trim().is_empty()).ok_or_else(|| format!("{key:?} is required and must be a non-empty string"))
}

fn opt_str(m: &Map<String, Value>, key: &str, max: usize) -> Result<Option<String>, String> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.chars().count() <= max => Ok(Some(s.clone())),
        Some(Value::String(_)) => Err(format!("{key:?} is longer than {max} characters")),
        Some(_) => Err(format!("{key:?} must be a string")),
    }
}

fn opt_uint(m: &Map<String, Value>, key: &str) -> Result<Option<u64>, String> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(|| format!("{key:?} must be a whole number")),
        Some(Value::String(s)) => s.trim().parse().map(Some).map_err(|_| format!("{key:?} must be a whole number")),
        Some(_) => Err(format!("{key:?} must be a whole number")),
    }
}

fn str_list(m: &Map<String, Value>, key: &str, max: usize) -> Result<Vec<String>, String> {
    let list = match m.get(key) {
        Some(Value::Array(a)) => a.as_slice(),
        Some(Value::String(_)) => return Err(format!("{key:?} must be a list of strings, not a single string")),
        _ => return Err(format!("{key:?} is required and must be a list of strings")),
    };
    if list.is_empty() || list.len() > max {
        return Err(format!("{key:?} must hold between 1 and {max} entries"));
    }
    list.iter().map(|v| v.as_str().map(String::from).ok_or_else(|| format!("every entry of {key:?} must be a string"))).collect()
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use crate::models::{ProfilePath, RegistryHive};
    use crate::pkgsource::InstallSource;
    use crate::safety_guard::{check_with, LinkResolver};
    use std::collections::HashMap;
    use std::path::PathBuf;

    pub struct Links(pub HashMap<PathBuf, PathBuf>);
    impl LinkResolver for Links {
        fn read_link(&self, p: &Path) -> Option<PathBuf> {
            self.0.get(p).cloned()
        }
    }

    /// A machine that exists only in memory. `measured` records which folders were really measured.
    pub struct FakeHost {
        pub windows: bool,
        pub apps: Vec<InstalledApp>,
        pub roots: Vec<ConfigRoot>,
        pub folders: HashMap<String, FolderInfo>,
        pub links: Links,
        pub measured: RefCell<Vec<String>>,
    }

    pub fn app(name: &str, source: InstallSource, id: Option<&str>) -> InstalledApp {
        InstalledApp {
            name: name.into(),
            version: Some("1.0".into()),
            publisher: None,
            install_location: None,
            estimated_size_bytes: None,
            hive: RegistryHive::None,
            registry_key: String::new(),
            winget_id: None,
            install_source: source,
            scoop_id: None,
            choco_id: None,
            package_id: id.map(String::from),
            profile_paths: vec![],
        }
    }

    pub fn with_profile(mut a: InstalledApp, path: &str) -> InstalledApp {
        a.profile_paths.push(ProfilePath { template: path.into(), resolved: Some(path.into()), exists: true, excludes: vec![] });
        a
    }

    impl FakeHost {
        pub fn linux() -> Self {
            let mut folders = HashMap::new();
            folders.insert(
                "/home/bob/project".to_string(),
                FolderInfo {
                    size_bytes: 3 << 30,
                    file_count: 90_000,
                    skipped_entries: 0,
                    children: vec![("node_modules".into(), 2 << 30, 80_000), ("src".into(), 1 << 20, 100), ("Target".into(), 900 << 20, 5000)],
                },
            );
            Self {
                windows: false,
                apps: vec![
                    with_profile(app("git", InstallSource::Apt, Some("git")), "/home/bob/.gitconfig"),
                    app("Firefox", InstallSource::Flatpak, Some("org.mozilla.firefox")),
                ],
                roots: vec![
                    ConfigRoot { label: ".bashrc".into(), path: "/home/bob/.bashrc".into(), kind: crate::linux_scan::RootKind::File },
                    ConfigRoot { label: "boot".into(), path: "/boot/grub".into(), kind: crate::linux_scan::RootKind::Dir },
                ],
                folders,
                links: Links(HashMap::from([(PathBuf::from("/home/bob/evil"), PathBuf::from("/boot/efi"))])),
                measured: RefCell::default(),
            }
        }
    }

    impl Host for FakeHost {
        fn windows(&self) -> bool {
            self.windows
        }
        fn scan(&self) -> Result<ScanData, String> {
            Ok(ScanData { windows: self.windows, apps: self.apps.clone(), roots: self.roots.clone(), user_folders: vec![("Documents".into(), "/home/bob/Documents".into())] })
        }
        fn folder(&self, path: &str) -> Result<FolderInfo, String> {
            self.measured.borrow_mut().push(path.to_string());
            self.folders.get(path).map(|f| FolderInfo { size_bytes: f.size_bytes, file_count: f.file_count, skipped_entries: 0, children: f.children.clone() }).ok_or_else(|| "cannot read it".to_string())
        }
        fn check(&self, path: &Path) -> Result<(), String> {
            check_with(path, Path::new("/"), &self.links).map_err(|v| v.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::*;
    use super::*;
    use crate::pkgsource::InstallSource;

    fn run(tb: &Toolbox, name: &str, args: &str) -> Value {
        serde_json::from_str(&tb.run(name, args)).expect("tool results are always JSON")
    }
    fn backup_box(h: &FakeHost) -> Toolbox<'_> {
        Toolbox::new(h, Task::SuggestBackup, RestoreIssues::default())
    }
    fn issues() -> RestoreIssues {
        RestoreIssues {
            failures: vec![Failure { area: "packages".into(), label: "Notepad++".into(), detail: "winget: not found".into() }],
            manual: vec![ManualEntry { name: "Obscure Tool".into(), reason: "no source".into(), hint: "winget".into() }],
        }
    }

    #[test]
    fn each_task_only_sees_its_own_whitelisted_tools() {
        let names = |t| specs(t).iter().map(|s| s.name).collect::<Vec<_>>();
        assert_eq!(names(Task::SuggestBackup), BACKUP_TOOLS);
        assert_eq!(names(Task::Diagnose), DIAGNOSE_TOOLS);
        // The six tools of the design, and nothing that runs commands.
        let all: std::collections::BTreeSet<_> = DEFS.iter().map(|d| d.name).collect();
        assert_eq!(all.len(), 6);
        assert!(!all.iter().any(|n| n.contains("shell") || n.contains("exec") || n.contains("run") || n.contains("install")));
        for s in specs(Task::SuggestBackup).iter().chain(specs(Task::Diagnose).iter()) {
            assert_eq!(s.parameters["type"], "object", "{}", s.name);
        }
    }

    #[test]
    fn unknown_and_off_task_tools_are_answered_with_an_error() {
        let h = FakeHost::linux();
        let tb = backup_box(&h);
        for name in ["run_shell", "exec", "install_package", "get_restore_failures", "propose_restore_fix", ""] {
            let r = run(&tb, name, "{}");
            assert!(r["error"].as_str().unwrap().contains("unknown tool"), "{name}: {r}");
        }
        assert!(run(&tb, "run_shell", "{}")["error"].as_str().unwrap().contains("scan_summary"));
    }

    #[test]
    fn broken_arguments_come_back_as_errors_with_an_example() {
        let h = FakeHost::linux();
        let tb = backup_box(&h);
        for args in ["{\"paths\": [", "not json", "[1,2]", "\"x\"", "{\"paths\": \"/home/bob\"}", "{\"paths\": []}", "{\"paths\": [1]}", "{}", "{\"paths\": null}"] {
            let r = run(&tb, "inspect_folder_sizes", args);
            let e = r["error"].as_str().unwrap_or_else(|| panic!("{args}: {r}"));
            assert!(e.contains("paths") || e.contains("JSON"), "{args}: {e}");
            assert!(e.contains("/home/me/Documents"), "an example is included: {e}");
        }
        assert!(h.measured.borrow().is_empty(), "nothing was measured");
        // Wrong types elsewhere.
        assert!(run(&tb, "check_path_safety", "{\"path\": 5}")["error"].as_str().unwrap().contains("string"));
        assert!(run(&tb, "scan_summary", "{\"limit\": \"many\"}")["error"].as_str().unwrap().contains("whole number"));
        assert!(run(&tb, "scan_summary", "{\"limit\": -3}")["error"].is_string());
    }

    #[test]
    fn forbidden_paths_are_refused_by_every_tool_that_takes_one() {
        let h = FakeHost::linux();
        let tb = backup_box(&h);
        let bad = ["/etc/fstab", "/boot/efi", "/boot/efi/EFI/ubuntu", "/etc/default/grub", "/etc/crypttab", "/proc/1/mem", "/dev/sda", "/sys/class", "/home/bob/../../etc/fstab", "/home/bob/evil/EFI", "//ETC//Fstab"];

        for p in bad {
            let r = run(&tb, "check_path_safety", &json!({"path": p}).to_string());
            assert_eq!(r["safe"], false, "{p}: {r}");
            assert!(r["reason"].as_str().unwrap().contains("protected"), "{p}: {r}");
        }
        for chunk in bad.chunks(MAX_FOLDERS) {
            let r = run(&tb, "inspect_folder_sizes", &json!({"paths": chunk}).to_string());
            for f in r["folders"].as_array().unwrap() {
                assert!(f["error"].as_str().unwrap().contains("protected"), "{f}");
            }
        }
        // More than the limit at once is an error, not a free pass.
        assert!(run(&tb, "inspect_folder_sizes", &json!({"paths": vec!["/home/bob"; MAX_FOLDERS + 1]}).to_string())["error"].is_string());
        assert!(h.measured.borrow().is_empty(), "a refused path is never measured: {:?}", h.measured.borrow());

        // propose_backup_plan: both lists are checked; nothing protected is recorded.
        let picks: Vec<Value> = bad.iter().map(|p| json!({"kind": "folder", "name": p, "reason": "x"})).collect();
        let r = run(&tb, "propose_backup_plan", &json!({"include": picks, "exclude": picks}).to_string());
        // Every entry fell out: that is an error naming why, not a recorded empty plan.
        let e = r["error"].as_str().unwrap();
        assert!(e.contains("nothing was recorded") && e.contains("is protected"), "{r}");
        assert!(tb.backup_proposal().is_none());
    }

    #[test]
    fn safe_paths_pass_and_relative_ones_are_not_accepted() {
        let h = FakeHost::linux();
        let tb = backup_box(&h);
        assert_eq!(run(&tb, "check_path_safety", r#"{"path": "/home/bob/.config"}"#)["safe"], true);
        assert_eq!(run(&tb, "check_path_safety", r#"{"path": "/bootstrap"}"#)["safe"], true, "look-alikes are fine");
        let r = run(&tb, "check_path_safety", r#"{"path": "Documents"}"#);
        assert_eq!(r["safe"], false);
        assert!(r["reason"].as_str().unwrap().contains("not an absolute path"));
        assert_eq!(run(&tb, "check_path_safety", "{\"path\": \"a\\u0000b\"}")["safe"], false);
    }

    #[test]
    fn folder_sizes_point_out_bulky_cache_like_folders() {
        let h = FakeHost::linux();
        let tb = backup_box(&h);
        let r = run(&tb, "inspect_folder_sizes", r#"{"paths": ["/home/bob/project", "/home/bob/missing"]}"#);
        let f = &r["folders"][0];
        assert_eq!((f["size"].as_str(), f["file_count"].as_u64()), (Some("3.0 GiB"), Some(90_000)));
        let bloat: Vec<&str> = f["bulky_cache_like_subfolders"].as_array().unwrap().iter().map(|b| b["name"].as_str().unwrap()).collect();
        assert_eq!(bloat, ["node_modules", "Target"], "matched case-insensitively, `src` is not bulky");
        assert!(r["folders"][1]["error"].as_str().unwrap().contains("cannot read"));
    }

    #[test]
    fn the_scan_summary_lists_apps_and_hides_protected_locations() {
        let h = FakeHost::linux();
        let tb = backup_box(&h);
        let r = run(&tb, "scan_summary", "{}");
        assert_eq!((r["os"].as_str(), r["app_count"].as_u64()), (Some("linux"), Some(2)));
        assert_eq!(r["apps"][0], json!({"name": "git", "source": "apt", "package": "git", "version": "1.0", "config_paths": ["/home/bob/.gitconfig"]}));
        assert_eq!(r["apps"][1]["source"], "flatpak");
        let roots: Vec<&str> = r["settings_locations"].as_array().unwrap().iter().map(|x| x["path"].as_str().unwrap()).collect();
        assert_eq!(roots, ["/home/bob/.bashrc"], "/boot/grub never reaches the model");
        assert_eq!(r["user_folders"][0], json!({"label": "Documents", "path": "/home/bob/Documents"}));
        assert_eq!(run(&tb, "scan_summary", r#"{"limit": 1}"#)["shown"], 1);
        assert_eq!(run(&tb, "scan_summary", "").get("error"), None, "empty arguments mean no arguments");
    }

    #[test]
    fn a_backup_plan_is_recorded_validated_and_replaced_by_the_next_one() {
        let h = FakeHost::linux();
        let tb = backup_box(&h);
        let args = json!({
            "include": [{"kind": "app", "name": "GIT", "reason": "dotfiles"}, {"kind": "app", "name": "Nope", "reason": "?"}, {"kind": "folder", "name": "/home/bob/Documents", "reason": "mine"}, {"kind": "tool", "name": "x"}, 7],
            "exclude": [{"kind": "folder", "name": "/home/bob/project/node_modules", "reason": "regenerated"}, {"kind": "app", "name": "git", "reason": "dup"}],
            "summary": "  keep what is yours  "
        });
        let r = run(&tb, "propose_backup_plan", &args.to_string());
        assert_eq!(r["recorded"], json!({"include": 2, "exclude": 1}));
        assert_eq!(r["rejected"].as_array().unwrap().len(), 4, "{r}");
        let p = tb.backup_proposal().unwrap();
        assert_eq!(p.include.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["git", "/home/bob/Documents"], "the scanned spelling wins");
        assert_eq!((p.exclude[0].name.as_str(), p.summary.as_str()), ("/home/bob/project/node_modules", "keep what is yours"));
        // A second valid call replaces the first.
        run(&tb, "propose_backup_plan", r#"{"include": [{"kind": "app", "name": "git", "reason": "x"}], "exclude": []}"#);
        assert_eq!(tb.backup_proposal().unwrap().include.len(), 1);
        // A call where nothing is valid is refused, names what fell out, and keeps the earlier plan.
        let r = run(&tb, "propose_backup_plan", r#"{"include": [{"kind": "app", "name": "Notion", "reason": "x"}, {"kind": "folder", "name": "/etc/fstab", "reason": "x"}], "exclude": []}"#);
        let e = r["error"].as_str().unwrap();
        assert!(e.contains("Notion: no scanned app has this name") && e.contains("/etc/fstab") && e.contains("scan_summary"), "{r}");
        assert_eq!(tb.backup_proposal().unwrap().include.len(), 1);
        let r = run(&tb, "propose_backup_plan", r#"{"include": [], "exclude": []}"#);
        assert!(r["error"].as_str().unwrap().contains("both lists were empty"), "{r}");
        // Missing lists are an error, not a silent empty plan.
        assert!(run(&tb, "propose_backup_plan", r#"{"include": []}"#)["error"].as_str().unwrap().contains("exclude"));
    }

    #[test]
    fn restore_failures_are_listed_with_their_errors() {
        let h = FakeHost::linux();
        let tb = Toolbox::new(&h, Task::Diagnose, issues());
        let r = run(&tb, "get_restore_failures", "{}");
        assert_eq!((r["failed_count"].as_u64(), r["manual_count"].as_u64()), (Some(1), Some(1)));
        assert_eq!(r["failed"][0], json!({"item": "Notepad++", "area": "packages", "error": "winget: not found"}));
        assert_eq!(r["manual"][0]["item"], "Obscure Tool");
        let long = RestoreIssues { failures: vec![Failure { label: "x".into(), detail: "e".repeat(5000), ..Default::default() }; 100], manual: vec![] };
        let r = run(&Toolbox::new(&h, Task::Diagnose, long), "get_restore_failures", "{}");
        assert_eq!(r["failed"].as_array().unwrap().len(), MAX_ITEMS_SHOWN);
        assert!(r["failed"][0]["error"].as_str().unwrap().chars().count() <= 501);
    }

    #[test]
    fn a_restore_fix_is_only_accepted_for_a_real_item_and_a_valid_action() {
        let mut h = FakeHost::linux();
        h.windows = true;
        let tb = Toolbox::new(&h, Task::Diagnose, issues());
        let fix = |a: Value| run(&tb, "propose_restore_fix", &a.to_string());

        let ok = fix(json!({"item": "notepad++", "action": "use_manager", "manager": "Scoop", "reason": "not on winget"}));
        assert_eq!(ok["recorded"], "Notepad++", "{ok}");
        assert!(fix(json!({"item": "Ghost", "action": "portable", "reason": "x"}))["error"].as_str().unwrap().contains("not one of the items"));
        assert!(fix(json!({"item": "Notepad++", "action": "use_manager", "manager": "apt", "reason": "x"}))["error"].as_str().unwrap().contains("must be one of"));
        assert!(fix(json!({"item": "Notepad++", "action": "use_manager", "manager": "scoop; rm -rf /", "reason": "x"}))["error"].is_string());
        assert!(fix(json!({"item": "Notepad++", "action": "format_disk", "reason": "x"}))["error"].as_str().unwrap().contains("action must be"));
        assert!(fix(json!({"item": "Notepad++", "action": "manual"}))["error"].as_str().unwrap().contains("steps"));

        // Direct links: https and installer files only, safe switches only.
        for url in ["http://example.com/a.exe", "https://example.com/a.zip", "https://user@example.com/a.exe", "https://example.com/a.exe; calc", "file:///c:/a.exe"] {
            assert!(fix(json!({"item": "Obscure Tool", "action": "direct_url", "url": url, "reason": "x"}))["error"].is_string(), "{url}");
        }
        assert!(fix(json!({"item": "Obscure Tool", "action": "direct_url", "url": "https://example.com/a.exe", "silent_args": "/S && calc", "reason": "x"}))["error"].as_str().unwrap().contains("silent_args"));
        let ok = fix(json!({"item": "Obscure Tool", "action": "direct_url", "url": "https://example.com/setup.exe", "silent_args": "/S", "reason": "vendor"}));
        assert_eq!(ok["proposals_so_far"], 2, "{ok}");
        // One proposal per item: the newer one wins.
        fix(json!({"item": "Notepad++", "action": "manual", "steps": "download it from the project site", "reason": "last resort"}));
        let all = tb.fix_proposals();
        assert_eq!(all.len(), 2);
        let np = all.iter().find(|f| f.item == "Notepad++").unwrap();
        assert_eq!((np.action.as_str(), np.manager.as_deref(), np.steps.is_some()), ("manual", None, true));
        let direct = all.iter().find(|f| f.item == "Obscure Tool").unwrap();
        assert_eq!((direct.url.as_deref(), direct.silent_args.as_deref()), (Some("https://example.com/setup.exe"), Some("/S")));
    }

    #[test]
    fn package_managers_are_checked_against_the_system_they_run_on() {
        let h = FakeHost::linux(); // Linux
        let tb = Toolbox::new(&h, Task::Diagnose, issues());
        let r = run(&tb, "propose_restore_fix", r#"{"item": "Obscure Tool", "action": "use_manager", "manager": "winget", "reason": "x"}"#);
        assert!(r["error"].as_str().unwrap().contains("must be one of"), "{r}");
        assert_eq!(run(&tb, "propose_restore_fix", r#"{"item": "Obscure Tool", "action": "use_manager", "manager": "flatpak", "reason": "x"}"#)["recorded"], "Obscure Tool");
    }

    #[test]
    fn huge_results_are_replaced_by_an_error() {
        let mut h = FakeHost::linux();
        h.apps = (0..2000).map(|i| app(&format!("{}{i}", "x".repeat(150)), InstallSource::Apt, Some("p"))).collect();
        let r = run(&backup_box(&h), "scan_summary", r#"{"limit": 200}"#);
        assert!(r["error"].as_str().unwrap().contains("too large"), "{}", r.to_string().len());
    }

    #[test]
    fn app_sources_serialize_the_way_the_model_reads_them() {
        assert_eq!(serde_json::to_value(InstallSource::Pacman).unwrap(), "pacman");
    }
}
