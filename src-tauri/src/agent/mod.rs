//! Local lightweight agent (ADL-0017): an OpenAI-compatible model on this computer reads the scan
//! and the restore report through a whitelist of read-only tools and *proposes* what to back up and
//! how to fix failed installs. It never runs anything itself; the person approves in the window.

pub mod config;
pub mod endpoint;
pub mod http;
pub mod llm;
pub mod runner;
pub mod tools;

use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::migrate::paths::Os;
use crate::{analyzer, platform, safety_guard, storage};
use config::AgentConfig;
use llm::{LlmClient, OpenAiClient};
use tools::{Failure, FolderInfo, Host, ManualEntry, RestoreIssues, ScanData};

pub use runner::{BackupSuggestion, DiagnoseResult};

/// The real machine behind the tools.
pub struct SystemHost;

impl Host for SystemHost {
    fn windows(&self) -> bool {
        cfg!(windows)
    }

    fn scan(&self) -> Result<ScanData, String> {
        let p = platform::current();
        let apps = p.scan_apps()?;
        let user_folders = storage::user_folders().into_iter().filter(|f| f.exists).map(|f| (f.label, f.path)).collect();
        Ok(ScanData { windows: p.os() == Os::Windows, apps, roots: p.config_roots(), user_folders })
    }

    fn folder(&self, path: &str) -> Result<FolderInfo, String> {
        let node = analyzer::analyze_directory(path, &[])?;
        Ok(FolderInfo {
            size_bytes: node.size_bytes,
            file_count: node.file_count,
            skipped_entries: node.skipped_entries,
            children: node.children.iter().map(|c| (c.name.clone(), c.size_bytes, c.file_count)).collect(),
        })
    }

    fn check(&self, path: &Path) -> Result<(), String> {
        safety_guard::check(path).map_err(|v| v.to_string())
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ConnectionTest {
    pub ok: bool,
    pub message: String,
    pub models: Vec<String>,
    /// Whether the configured model is among the server's models (`None` when none is configured).
    pub model_found: Option<bool>,
}

/// Asks the server for its models. Never panics; every failure is a readable message.
pub fn test_connection(cfg: &AgentConfig) -> ConnectionTest {
    let fail = |message: String| ConnectionTest { ok: false, message, models: vec![], model_found: None };
    let client = match OpenAiClient::new(cfg) {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    match client.list_models() {
        Ok(models) => {
            let model_found = (!cfg.model.is_empty()).then(|| models.iter().any(|m| m == &cfg.model || m.strip_suffix(":latest") == Some(cfg.model.as_str())));
            let message = match (model_found, models.len()) {
                (Some(false), _) => format!("Connected, but the server does not list the model {:?}. Pick one from the list.", cfg.model),
                (None, _) => format!("Connected. {} model(s) available; choose one.", models.len()),
                (Some(true), _) => format!("Connected. The model {:?} is available.", cfg.model),
            };
            ConnectionTest { ok: model_found != Some(false), message, models: models.into_iter().take(50).collect(), model_found }
        }
        Err(e) => fail(e),
    }
}

pub fn suggest_backup(cfg: &AgentConfig, cancel: &AtomicBool) -> Result<BackupSuggestion, String> {
    suggest_backup_traced(cfg, cancel, &|_| {})
}

/// Like [`suggest_backup`], with one line per step handed to `trace` (the CLI's `--verbose`).
pub fn suggest_backup_traced(cfg: &AgentConfig, cancel: &AtomicBool, trace: runner::Trace) -> Result<BackupSuggestion, String> {
    runner::suggest_backup_traced(&OpenAiClient::new(cfg)? as &dyn LlmClient, &SystemHost, cancel, trace)
}

pub fn diagnose(cfg: &AgentConfig, issues: RestoreIssues, cancel: &AtomicBool) -> Result<DiagnoseResult, String> {
    diagnose_traced(cfg, issues, cancel, &|_| {})
}

pub fn diagnose_traced(cfg: &AgentConfig, issues: RestoreIssues, cancel: &AtomicBool, trace: runner::Trace) -> Result<DiagnoseResult, String> {
    runner::diagnose_traced(&OpenAiClient::new(cfg)? as &dyn LlmClient, &SystemHost, issues, cancel, trace)
}

// ---- Reading a saved restore report -----------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default)]
struct OutcomeLite {
    label: String,
    status: String,
    detail: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ReportLite {
    files: Vec<OutcomeLite>,
    registry: Vec<OutcomeLite>,
    packages: Vec<OutcomeLite>,
    extensions: Vec<OutcomeLite>,
    manual: Vec<ManualEntry>,
    boot: Option<serde_json::Value>,
}

/// `PRE restore` prints one JSON line per event, then the report as indented JSON. A file saved from
/// its output therefore holds both: take the report, which starts at the last `{` alone on a line.
fn report_json(text: &str) -> String {
    let t = text.trim_start_matches('\u{feff}').trim();
    if serde_json::from_str::<serde_json::Value>(t).is_ok() {
        return t.to_string();
    }
    let start = t.match_indices("\n{\n").map(|(i, _)| i + 1).last().or_else(|| t.starts_with("{\n").then_some(0));
    match start {
        Some(i) => serde_json::Deserializer::from_str(&t[i..]).into_iter::<serde_json::Value>().next().and_then(Result::ok).map(|v| v.to_string()).unwrap_or_default(),
        None => String::new(),
    }
}

/// The failed items of a `PipelineReport` serialized as JSON (what the restore window and
/// `--auto-restore` produce). Only the fields it needs are read, so report changes do not break it.
pub fn issues_from_report(text: &str) -> Result<RestoreIssues, String> {
    let r: ReportLite = serde_json::from_str(&report_json(text)).map_err(|e| format!("this is not a restore report: {e}"))?;
    let mut failures = Vec::new();
    for (area, items) in [("files", r.files), ("registry", r.registry), ("packages", r.packages), ("extensions", r.extensions)] {
        failures.extend(items.into_iter().filter(|o| o.status == "failed").map(|o| Failure { area: area.into(), label: o.label, detail: o.detail }));
    }
    if let Some(b) = r.boot.filter(|b| b["result"] == "failed") {
        failures.push(Failure { area: "boot".into(), label: "Boot guard".into(), detail: b["detail"].as_str().unwrap_or("").to_string() });
    }
    Ok(RestoreIssues { failures, manual: r.manual })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_yields_only_its_failed_items_and_the_manual_list() {
        let report = r#"{
            "dry_run": false, "source_os": "windows", "target_os": "windows", "gate": {}, "warnings": [],
            "files": [{"label":"VS Code","status":"done","detail":""},{"label":"Docs","status":"failed","detail":"disk full"}],
            "registry": [], "extensions": [{"label":"ms-python","status":"failed","detail":"offline"}],
            "packages": [{"label":"Notepad++","status":"failed","detail":"winget: not found","attempts":3},{"label":"Git","status":"done","detail":"","attempts":1}],
            "manual": [{"name":"Obscure Tool","reason":"no source","hint":"winget"}],
            "boot": {"result":"failed","detail":"EFI not mounted"}
        }"#;
        let i = issues_from_report(report).unwrap();
        let got: Vec<(&str, &str)> = i.failures.iter().map(|f| (f.area.as_str(), f.label.as_str())).collect();
        assert_eq!(got, [("files", "Docs"), ("packages", "Notepad++"), ("extensions", "ms-python"), ("boot", "Boot guard")]);
        assert_eq!(i.failures[3].detail, "EFI not mounted");
        assert_eq!(i.manual[0].name, "Obscure Tool");
        assert!(issues_from_report("{}").unwrap().is_empty());
        // A saved console log: event lines first, then the indented report, then more text.
        let log = format!("PRE: restoring from /x\n{{\"track\":\"gate\",\"state\":\"done\"}}\n{{\n  \"files\": [],\n  \"packages\": [{{\"label\": \"Git\", \"status\": \"failed\", \"detail\": \"x\"}}]\n}}\nexit 2\n");
        assert_eq!(issues_from_report(&log).unwrap().failures[0].label, "Git");
        assert!(issues_from_report("PRE: restoring\nno report here\n").is_err());
        assert!(issues_from_report("[1]").is_err());
        assert!(issues_from_report("nope").unwrap_err().contains("not a restore report"));
    }

    #[test]
    fn a_connection_test_refuses_remote_addresses_without_connecting() {
        let cfg = AgentConfig { base_url: "http://203.0.113.9:11434/v1".into(), ..Default::default() };
        let t = test_connection(&cfg);
        assert!(!t.ok && t.message.contains("not a local address") && t.models.is_empty());
    }

    #[test]
    fn a_connection_test_reads_the_model_list_from_a_local_server() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).unwrap();
                let body = br#"{"data":[{"id":"qwen2.5:7b"},{"id":"llama3:latest"}]}"#;
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                let _ = s.write_all(body);
            }
        });
        let cfg = |model: &str| AgentConfig { base_url: format!("http://127.0.0.1:{port}/v1"), model: model.into(), timeout_secs: 5, ..Default::default() };
        let ok = test_connection(&cfg("llama3"));
        assert!(ok.ok && ok.model_found == Some(true) && ok.models == ["qwen2.5:7b", "llama3:latest"], "{ok:?}");
        let missing = test_connection(&cfg("other"));
        assert!(!missing.ok && missing.model_found == Some(false) && missing.message.contains("does not list"), "{missing:?}");
        server.join().unwrap();
    }
}
