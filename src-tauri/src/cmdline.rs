//! Command-line commands that need no window (ADL-0016): `PRE scan`, `PRE backup`, `PRE restore`.
//! They work on Linux and Windows alike. `restore` is the headless restore of `--auto-restore`
//! (same pipeline, same gate); `scan` and `backup` use the platform scan and the normal backup engine.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use serde::Serialize;

use crate::cli::{self, CliArgs, EXIT_ABORTED, EXIT_OK, EXIT_USAGE};
use crate::linux_scan::ConfigRoot;
use crate::migrate::packages::Pm;
use crate::models::{AppSelection, BackupRequest, InstalledApp, PackageRef};
use crate::pkgsource::InstallSource;

pub const USAGE: &str = "usage: PRE scan [--json]
       PRE agent suggest-backup [--json] [--verbose]
       PRE agent diagnose --report <saved output of PRE restore> [--json] [--verbose]\n       PRE backup --target <mount point or drive> [--all | --app <name>...] [--config] [--path <folder>...] [--dry-run]\n       PRE restore [--bundle <dir>] [--target-user <name>] [--dry-run] [--install-scoop]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Scan { json: bool },
    Agent(AgentCmd),
    Backup(BackupArgs),
    Restore(CliArgs),
}

/// The local model's two jobs (ADL-0017). Both only print proposals; nothing is changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCmd {
    SuggestBackup { json: bool, verbose: bool },
    Diagnose { report: PathBuf, json: bool, verbose: bool },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupArgs {
    pub target: String,
    /// Every scanned app or package.
    pub all: bool,
    pub apps: Vec<String>,
    /// Add the discovered settings folders and dotfiles (`~/.config`, `~/.local/share`, `.bashrc`, ...).
    pub config: bool,
    pub paths: Vec<String>,
    pub dry_run: bool,
}

/// `Ok(None)`: the first argument is not one of these commands (a window or `--auto-restore` start).
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Option<Command>, String> {
    let mut it = args.into_iter().map(|a| a.to_string_lossy().into_owned());
    let Some(first) = it.next() else { return Ok(None) };
    let rest: Vec<String> = it.collect();
    match first.as_str() {
        "scan" => {
            let mut json = false;
            for a in &rest {
                match a.as_str() {
                    "--json" if !json => json = true,
                    other => return Err(format!("scan: unexpected argument {other:?}")),
                }
            }
            Ok(Some(Command::Scan { json }))
        }
        "agent" => parse_agent(&rest).map(|a| Some(Command::Agent(a))),
        "backup" => parse_backup(&rest).map(|b| Some(Command::Backup(b))),
        "restore" => parse_restore(&rest).map(|r| Some(Command::Restore(r))),
        _ => Ok(None),
    }
}

/// The value after `flag`, never another flag.
fn value<'a>(flag: &str, it: &mut impl Iterator<Item = &'a String>) -> Result<String, String> {
    match it.next() {
        Some(v) if !v.starts_with("--") && !v.is_empty() => Ok(v.clone()),
        _ => Err(format!("{flag} needs a value")),
    }
}

fn parse_agent(rest: &[String]) -> Result<AgentCmd, String> {
    let Some((sub, flags)) = rest.split_first() else {
        return Err("agent needs a task: suggest-backup or diagnose".into());
    };
    let (mut json, mut verbose, mut report) = (false, false, None::<PathBuf>);
    let mut it = flags.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" if !json => json = true,
            "--verbose" if !verbose => verbose = true,
            "--report" if sub == "diagnose" && report.is_none() => report = Some(PathBuf::from(value(a, &mut it)?)),
            other => return Err(format!("agent {sub}: unexpected argument {other:?}")),
        }
    }
    match sub.as_str() {
        "suggest-backup" => Ok(AgentCmd::SuggestBackup { json, verbose }),
        "diagnose" => Ok(AgentCmd::Diagnose { report: report.ok_or("agent diagnose needs --report <file>")?, json, verbose }),
        other => Err(format!("unknown agent task {other:?}; use suggest-backup or diagnose")),
    }
}

fn parse_backup(rest: &[String]) -> Result<BackupArgs, String> {
    let mut out = BackupArgs::default();
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--target" if out.target.is_empty() => out.target = value(a, &mut it)?,
            "--all" => out.all = true,
            "--app" => out.apps.push(value(a, &mut it)?),
            "--config" => out.config = true,
            "--path" => out.paths.push(value(a, &mut it)?),
            "--dry-run" => out.dry_run = true,
            other => return Err(format!("backup: unexpected argument {other:?}")),
        }
    }
    if out.target.is_empty() {
        return Err("backup needs --target <mount point or drive>".into());
    }
    if !out.all && out.apps.is_empty() && !out.config && out.paths.is_empty() {
        return Err("backup needs something to back up: --all, --app, --config or --path".into());
    }
    Ok(out)
}

fn parse_restore(rest: &[String]) -> Result<CliArgs, String> {
    let mut out = CliArgs::default();
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--bundle" if out.bundle.is_none() => out.bundle = Some(PathBuf::from(value(a, &mut it)?)),
            "--target-user" if out.target_user.is_none() => {
                let v = value(a, &mut it)?;
                if !cli::valid_user_name(&v) {
                    return Err(format!("{v:?} is not a valid user name"));
                }
                out.target_user = Some(v);
            }
            "--dry-run" => out.dry_run = true,
            "--install-scoop" => out.install_scoop = true,
            other => return Err(format!("restore: unexpected argument {other:?}")),
        }
    }
    out.headless = true; // a command-line restore never opens the window
    Ok(out)
}

// ---- scan ------------------------------------------------------------------------------------

#[derive(Serialize)]
struct ScanOutput<'a> {
    os: &'static str,
    apps: &'a [InstalledApp],
    config_roots: &'a [ConfigRoot],
}

pub fn render_scan(os: &'static str, apps: &[InstalledApp], roots: &[ConfigRoot], json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(&ScanOutput { os, apps, config_roots: roots }).unwrap_or_default();
    }
    let mut out = format!("{os}: {} app(s), {} settings location(s)\n", apps.len(), roots.len());
    for a in apps {
        let id = a.package_id.as_deref().or(a.winget_id.as_deref()).unwrap_or("-");
        out.push_str(&format!("  [{}] {} ({id})\n", format!("{:?}", a.install_source).to_lowercase(), a.name));
    }
    for r in roots {
        out.push_str(&format!("  settings: {} ({})\n", r.path.display(), r.label));
    }
    out
}

// ---- backup ----------------------------------------------------------------------------------

fn package_of(app: &InstalledApp) -> Option<PackageRef> {
    let id = app.package_id.clone()?;
    let pm = match app.install_source {
        InstallSource::Apt => Pm::Apt,
        InstallSource::Pacman => Pm::Pacman,
        InstallSource::Flatpak => Pm::Flatpak,
        InstallSource::Snap => Pm::Snap,
        _ => return None,
    };
    Some(PackageRef { pm, id })
}

/// The backup request for `args`, from what the platform scan found. Names are matched without
/// regard to case, against the display name and the package id.
pub fn build_request(args: &BackupArgs, apps: &[InstalledApp], roots: &[ConfigRoot]) -> Result<BackupRequest, String> {
    let selection = |a: &InstalledApp| AppSelection { name: a.name.clone(), version: a.version.clone(), package: package_of(a), ..Default::default() };
    let mut selected: Vec<AppSelection> = if args.all { apps.iter().map(selection).collect() } else { Vec::new() };
    for wanted in &args.apps {
        let found = apps.iter().find(|a| a.name.eq_ignore_ascii_case(wanted) || a.package_id.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(wanted)));
        match found {
            Some(a) if !selected.iter().any(|s| s.name == a.name) => selected.push(selection(a)),
            Some(_) => {}
            None => return Err(format!("no installed app or package named {wanted:?} (see `PRE scan`)")),
        }
    }
    let mut custom_paths = args.paths.clone();
    if args.config {
        custom_paths.extend(roots.iter().map(|r| r.path.to_string_lossy().into_owned()));
    }
    Ok(BackupRequest { target_root: args.target.clone(), apps: selected, custom_paths, ..Default::default() })
}

// ---- running ---------------------------------------------------------------------------------

pub fn run(cmd: Command) -> i32 {
    match cmd {
        Command::Restore(args) => cli::run(args),
        Command::Scan { json } => {
            let platform = crate::platform::current();
            let os = if platform.os() == crate::migrate::paths::Os::Windows { "windows" } else { "linux" };
            let apps = match platform.scan_apps() {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("PRE: {e}");
                    // Settings can still be listed when no package manager answered.
                    Vec::new()
                }
            };
            println!("{}", render_scan(os, &apps, &platform.config_roots(), json));
            EXIT_OK
        }
        Command::Backup(args) => run_backup(&args),
        Command::Agent(cmd) => run_agent(cmd),
    }
}

// ---- agent -----------------------------------------------------------------------------------

pub fn render_suggestion(s: &crate::agent::BackupSuggestion) -> String {
    let mut out = String::from("Suggested backup (nothing has been changed; review it, then use `PRE backup` or the window):\n");
    for (title, picks) in [("Keep", &s.include), ("Leave out", &s.exclude)] {
        out.push_str(&format!("\n{title}:\n"));
        for p in picks {
            out.push_str(&format!("  [{}] {} - {}\n", p.kind, p.name, p.reason));
        }
        if picks.is_empty() {
            out.push_str("  (nothing)\n");
        }
    }
    if !s.summary.is_empty() {
        out.push_str(&format!("\n{}\n", s.summary));
    }
    if s.truncated {
        out.push_str("Note: the model hit the step limit; this may be incomplete.\n");
    }
    out
}

pub fn render_diagnosis(d: &crate::agent::DiagnoseResult) -> String {
    let mut out = String::from("Proposed fixes (nothing has been installed or changed):\n");
    for f in &d.fixes {
        let how = match f.action.as_str() {
            "use_manager" => format!("install with {}", f.manager.as_deref().unwrap_or("?")),
            "direct_url" => format!("download {} (check the link yourself first){}", f.url.as_deref().unwrap_or("?"), f.silent_args.as_deref().map(|a| format!(", silent switches {a}")).unwrap_or_default()),
            "portable" => "copy its folder from the backup (portable)".to_string(),
            _ => f.steps.clone().unwrap_or_else(|| "do it by hand".into()),
        };
        out.push_str(&format!("  {}: {how} - {}\n", f.item, f.reason));
    }
    if !d.unaddressed.is_empty() {
        out.push_str(&format!("No proposal for: {}\n", d.unaddressed.join(", ")));
    }
    if !d.summary.is_empty() {
        out.push_str(&format!("\n{}\n", d.summary));
    }
    if d.truncated {
        out.push_str("Note: the model hit the step limit; this may be incomplete.\n");
    }
    out
}

fn run_agent(cmd: AgentCmd) -> i32 {
    let cfg = match crate::agent::config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("PRE: {e}");
            return EXIT_ABORTED;
        }
    };
    let cancel = AtomicBool::new(false);
    // The step trace goes to stderr so `--json` output on stdout stays machine-readable.
    let trace_to = |verbose: bool| {
        move |line: &str| {
            if verbose {
                eprintln!("PRE agent: {line}");
            }
        }
    };
    let (json, result) = match cmd {
        AgentCmd::SuggestBackup { json, verbose } => (json, crate::agent::suggest_backup_traced(&cfg, &cancel, &trace_to(verbose)).map(|s| (render_suggestion(&s), serde_json::to_string_pretty(&s)))),
        AgentCmd::Diagnose { report, json, verbose } => {
            let issues = std::fs::read_to_string(&report).map_err(|e| format!("cannot read {}: {e}", report.display())).and_then(|t| crate::agent::issues_from_report(&t));
            (json, issues.and_then(|i| crate::agent::diagnose_traced(&cfg, i, &cancel, &trace_to(verbose))).map(|d| (render_diagnosis(&d), serde_json::to_string_pretty(&d))))
        }
    };
    match result {
        Ok((text, js)) => {
            println!("{}", if json { js.unwrap_or_default() } else { text });
            EXIT_OK
        }
        Err(e) => {
            eprintln!("PRE: {e}");
            EXIT_ABORTED
        }
    }
}

fn run_backup(args: &BackupArgs) -> i32 {
    let platform = crate::platform::current();
    let apps = platform.scan_apps().unwrap_or_default();
    let req = match build_request(args, &apps, &platform.config_roots()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("PRE: {e}");
            return EXIT_USAGE;
        }
    };
    let plan = crate::backup::build_plan(&req);
    for note in &plan.notes {
        println!("note: {note}");
    }
    if !plan.problems.is_empty() {
        for p in &plan.problems {
            eprintln!("PRE: {p}");
        }
        return EXIT_ABORTED;
    }
    println!(
        "plan: {} source(s), {} package(s) to reinstall, {} bytes, destination {}{}",
        plan.sources.len(),
        plan.reinstall_only.len(),
        plan.sources.iter().map(|s| s.size_bytes).sum::<u64>(),
        plan.backup_root,
        if plan.fat32_split { " (FAT32: parts of 2 GiB)" } else { "" }
    );
    if args.dry_run {
        return EXIT_OK;
    }
    match crate::backup::run_backup(&req, &AtomicBool::new(false), &mut |_| {}) {
        Ok(result) => {
            println!("{}", serde_json::to_string(&result).unwrap_or_default());
            EXIT_OK
        }
        Err(e) => {
            eprintln!("PRE: {e}");
            EXIT_ABORTED
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux_scan::{self, Package, RootKind};

    fn args(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }
    fn cmd(v: &[&str]) -> Command {
        parse(args(v)).unwrap().unwrap()
    }

    #[test]
    fn the_three_commands_parse_and_anything_else_is_left_to_the_window_cli() {
        assert_eq!(cmd(&["scan"]), Command::Scan { json: false });
        assert_eq!(cmd(&["scan", "--json"]), Command::Scan { json: true });
        assert_eq!(parse(args(&[])).unwrap(), None);
        assert_eq!(parse(args(&["--auto-restore", "--dry-run"])).unwrap(), None);
        let Command::Backup(b) = cmd(&["backup", "--target", "/media/bob/USB", "--app", "git", "--app", "vim", "--config", "--path", "/home/bob/Docs", "--dry-run"]) else { panic!() };
        assert_eq!((b.target.as_str(), b.apps.as_slice(), b.config, b.paths.as_slice(), b.dry_run), ("/media/bob/USB", &["git".to_string(), "vim".to_string()][..], true, &["/home/bob/Docs".to_string()][..], true));
        let Command::Restore(r) = cmd(&["restore", "--bundle", "/media/bob/USB/PRE_RECOVERY", "--target-user", "bob", "--dry-run"]) else { panic!() };
        assert_eq!((r.dry_run, r.headless, r.target_user.as_deref(), r.bundle.is_some()), (true, true, Some("bob"), true));
    }

    #[test]
    fn the_agent_commands_parse() {
        assert_eq!(cmd(&["agent", "suggest-backup"]), Command::Agent(AgentCmd::SuggestBackup { json: false, verbose: false }));
        assert_eq!(cmd(&["agent", "suggest-backup", "--json"]), Command::Agent(AgentCmd::SuggestBackup { json: true, verbose: false }));
        assert_eq!(cmd(&["agent", "suggest-backup", "--verbose", "--json"]), Command::Agent(AgentCmd::SuggestBackup { json: true, verbose: true }));
        assert_eq!(cmd(&["agent", "diagnose", "--report", "r.txt", "--json"]), Command::Agent(AgentCmd::Diagnose { report: PathBuf::from("r.txt"), json: true, verbose: false }));
        assert_eq!(cmd(&["agent", "diagnose", "--verbose", "--report", "r.txt"]), Command::Agent(AgentCmd::Diagnose { report: PathBuf::from("r.txt"), json: false, verbose: true }));
        for (v, why) in [
            (&["agent"][..], "needs a task"),
            (&["agent", "chat"], "unknown agent task"),
            (&["agent", "diagnose"], "needs --report"),
            (&["agent", "diagnose", "--report"], "needs a value"),
            (&["agent", "suggest-backup", "--report", "x"], "unexpected"),
            (&["agent", "suggest-backup", "--shell", "ls"], "unexpected"),
        ] {
            assert!(parse(args(v)).unwrap_err().contains(why), "{v:?}");
        }
    }

    #[test]
    fn suggestions_and_diagnoses_print_readably_and_say_nothing_was_changed() {
        use crate::agent::tools::{FixProposal, Pick};
        let pick = |k: &str, n: &str| Pick { kind: k.into(), name: n.into(), reason: "why".into() };
        let s = crate::agent::BackupSuggestion { include: vec![pick("app", "git")], exclude: vec![], summary: "short".into(), steps: 3, truncated: true };
        let t = render_suggestion(&s);
        assert!(t.contains("nothing has been changed") && t.contains("[app] git - why") && t.contains("(nothing)") && t.contains("step limit"), "{t}");
        let fix = |item: &str, action: &str| FixProposal { item: item.into(), action: action.into(), manager: Some("scoop".into()), url: Some("https://x.example/a.exe".into()), silent_args: Some("/S".into()), steps: Some("do X".into()), reason: "r".into() };
        let d = crate::agent::DiagnoseResult { fixes: vec![fix("A", "use_manager"), fix("B", "direct_url"), fix("C", "manual")], unaddressed: vec!["D".into()], summary: String::new(), steps: 2, truncated: false };
        let t = render_diagnosis(&d);
        assert!(t.contains("A: install with scoop") && t.contains("B: download https://x.example/a.exe (check the link yourself first), silent switches /S") && t.contains("C: do X") && t.contains("No proposal for: D"), "{t}");
    }

    #[test]
    fn bad_command_lines_are_refused_with_a_reason() {
        for (v, why) in [
            (&["scan", "--yaml"][..], "unexpected"),
            (&["backup", "--all"], "needs --target"),
            (&["backup", "--target", "/mnt/x"], "something to back up"),
            (&["backup", "--target", "--all"], "needs a value"),
            (&["backup", "--target", "/mnt/x", "--all", "--wat"], "unexpected"),
            (&["restore", "--target-user", "../root"], "not a valid user name"),
            (&["restore", "--bundle"], "needs a value"),
            (&["restore", "--bundle", "a", "--bundle", "b"], "unexpected"),
        ] {
            let e = parse(args(v)).unwrap_err();
            assert!(e.contains(why), "{v:?}: {e}");
        }
    }

    fn scanned() -> Vec<InstalledApp> {
        linux_scan::to_installed_apps(&[
            Package { manager: Pm::Apt, id: "git".into(), name: "git".into(), version: Some("2.43".into()) },
            Package { manager: Pm::Flatpak, id: "org.mozilla.firefox".into(), name: "Firefox".into(), version: None },
            Package { manager: Pm::Snap, id: "code".into(), name: "code".into(), version: None },
        ])
    }
    fn roots() -> Vec<ConfigRoot> {
        vec![ConfigRoot { label: ".bashrc".into(), path: "/home/bob/.bashrc".into(), kind: RootKind::File }, ConfigRoot { label: "XDG".into(), path: "/home/bob/.config".into(), kind: RootKind::Dir }]
    }

    #[test]
    fn a_backup_request_carries_each_package_with_its_manager_and_the_config_roots() {
        let all = build_request(&BackupArgs { target: "/mnt/u".into(), all: true, config: true, ..Default::default() }, &scanned(), &roots()).unwrap();
        assert_eq!(all.apps.len(), 3);
        let pm_of = |name: &str| all.apps.iter().find(|a| a.name == name).unwrap().package.as_ref().map(|p| (p.pm, p.id.clone()));
        assert_eq!(pm_of("git"), Some((Pm::Apt, "git".into())));
        assert_eq!(pm_of("Firefox"), Some((Pm::Flatpak, "org.mozilla.firefox".into())));
        assert_eq!(pm_of("code"), Some((Pm::Snap, "code".into())));
        assert_eq!(all.custom_paths, ["/home/bob/.bashrc", "/home/bob/.config"]);
        assert_eq!(all.target_root, "/mnt/u");

        // By display name or package id, in any case; no duplicates; an unknown name is an error.
        let some = build_request(&BackupArgs { target: "/mnt/u".into(), apps: vec!["FIREFOX".into(), "org.mozilla.firefox".into(), "git".into()], ..Default::default() }, &scanned(), &[]).unwrap();
        assert_eq!(some.apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Firefox", "git"]);
        let err = build_request(&BackupArgs { target: "/mnt/u".into(), apps: vec!["nope".into()], ..Default::default() }, &scanned(), &[]).unwrap_err();
        assert!(err.contains("nope"));
    }

    #[test]
    fn the_scan_prints_as_text_and_as_json() {
        let text = render_scan("linux", &scanned(), &roots(), false);
        assert!(text.starts_with("linux: 3 app(s), 2 settings location(s)"), "{text}");
        assert!(text.contains("git (git)") && text.contains("[flatpak] Firefox (org.mozilla.firefox)") && text.contains("settings: /home/bob/.config"));
        let json: serde_json::Value = serde_json::from_str(&render_scan("linux", &scanned(), &roots(), true)).unwrap();
        assert_eq!(json["os"], "linux");
        assert_eq!(json["apps"].as_array().unwrap().len(), 3);
        assert_eq!(json["apps"][0]["install_source"], "snap"); // sorted by name: code, Firefox, git
        assert_eq!(json["apps"][2]["install_source"], "apt");
        assert_eq!(json["config_roots"][1]["kind"], "dir");
    }
}
