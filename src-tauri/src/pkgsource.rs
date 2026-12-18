//! Where an app is reinstalled from, and the fallback chain `winget` -> `scoop` -> `chocolatey`
//! (ADL-0015). Pure decisions and command builders live here; the real process calls are behind
//! [`crate::restore::Installer`], so everything below is tested without touching the machine.
//!
//! Nothing here installs a package manager on its own: Scoop is bootstrapped only when the person
//! opted in, Chocolatey is only used when it is already present (it needs an elevated shell).

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::migrate::packages::Pm;
use crate::models::InstallStatus;
use crate::restore::Installer;

/// How an app comes back on the new system, shown as a small tag next to it in the scan list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallSource {
    Winget,
    Scoop,
    /// Chocolatey (`choco`).
    Choco,
    /// A recorded installer download (`direct_url`) is the only automatic way.
    Direct,
    /// Linux package managers (ADL-0016).
    Apt,
    Pacman,
    Flatpak,
    Snap,
    /// Its folder travels inside the zstd bundle; nothing is installed.
    Portable,
    /// Nothing automatic is known: it is listed for the person to install by hand.
    Manual,
}

/// Package ids of the non-winget managers, plus an optional direct installer download.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AltIds {
    pub scoop: Option<String>,
    pub choco: Option<String>,
}

/// A silent installer download recorded at backup time (`direct_url` / `silent_args` in the manifest).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Direct {
    pub url: String,
    pub silent_args: Option<String>,
}

/// Everything known about how to reinstall one app, in the order the chain tries it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallSpec {
    pub winget: Option<String>,
    pub scoop: Option<String>,
    pub choco: Option<String>,
    pub direct: Option<Direct>,
}

impl InstallSpec {
    /// The first source of the chain that has an id (`Manual` when there is none).
    pub fn primary(&self) -> InstallSource {
        if self.winget.is_some() {
            InstallSource::Winget
        } else if self.scoop.is_some() {
            InstallSource::Scoop
        } else if self.choco.is_some() {
            InstallSource::Choco
        } else if self.direct.is_some() {
            InstallSource::Direct
        } else {
            InstallSource::Manual
        }
    }

    pub fn has_any(&self) -> bool {
        self.primary() != InstallSource::Manual
    }

    /// Package-manager steps in order: winget, scoop, chocolatey. Ids that are not safe are dropped.
    pub fn steps(&self) -> Vec<(Pm, String)> {
        let mut out = Vec::new();
        if let Some(id) = self.winget.as_deref().filter(|i| crate::restore::is_valid_winget_id(i)) {
            out.push((Pm::Winget, id.to_string()));
        }
        if let Some(id) = self.scoop.as_deref().filter(|i| is_valid_scoop_id(i)) {
            out.push((Pm::Scoop, id.to_string()));
        }
        if let Some(id) = self.choco.as_deref().filter(|i| is_valid_choco_id(i)) {
            out.push((Pm::Choco, id.to_string()));
        }
        out
    }

    /// The label used in reports: the first id of the chain, or the app name.
    pub fn display_id(&self, fallback: &str) -> String {
        self.winget.clone().or_else(|| self.scoop.clone()).or_else(|| self.choco.clone()).unwrap_or_else(|| fallback.to_string())
    }
}

// ---- Static mapping ------------------------------------------------------------------------

/// Scoop / Chocolatey ids of the apps in the rule dictionary (by winget id) and of a few common
/// apps that have no winget package. `scoop` ids with a bucket prefix (`extras/vlc`) are fine.
const ALT_TABLE: &[(&str, Option<&str>, Option<&str>)] = &[
    ("Git.Git", Some("git"), Some("git")),
    ("Mozilla.Firefox", Some("extras/firefox"), Some("firefox")),
    ("Google.Chrome", Some("extras/googlechrome"), Some("googlechrome")),
    ("Brave.Brave", Some("extras/brave"), Some("brave")),
    ("Microsoft.VisualStudioCode", Some("extras/vscode"), Some("vscode")),
    ("Discord.Discord", Some("extras/discord"), Some("discord")),
    ("SlackTechnologies.Slack", Some("extras/slack"), Some("slack")),
    ("Telegram.TelegramDesktop", Some("extras/telegram"), Some("telegram")),
    ("Notepad++.Notepad++", Some("extras/notepadplusplus"), Some("notepadplusplus")),
    ("OBSProject.OBSStudio", Some("extras/obs-studio"), Some("obs-studio")),
    ("Microsoft.PowerToys", Some("extras/powertoys"), Some("powertoys")),
    ("VideoLAN.VLC", Some("extras/vlc"), Some("vlc")),
    ("7zip.7zip", Some("7zip"), Some("7zip")),
    ("Notion.Notion", None, Some("notion")),
    ("JetBrains.IntelliJIDEA.Community", Some("extras/idea"), Some("intellijidea-community")),
    ("JetBrains.PyCharm.Community", Some("extras/pycharm"), Some("pycharm-community")),
    // No winget package, but one in another manager.
    ("name:Everything", Some("extras/everything"), Some("everything")),
    ("name:ShareX", Some("extras/sharex"), Some("sharex")),
    ("name:Wireshark", Some("extras/wireshark"), Some("wireshark")),
    ("name:WinDirStat", Some("extras/windirstat"), Some("windirstat")),
];

/// The display name is the app name, optionally followed by a version (`Everything 1.4.1.1024`).
fn name_matches(lname: &str, key: &str) -> bool {
    match lname.strip_prefix(key) {
        Some("") => true,
        Some(rest) => rest.strip_prefix(' ').is_some_and(|r| r.trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit())),
        None => false,
    }
}

/// Scoop / Chocolatey ids for an app, from the table above. `name` is the registry display name.
pub fn static_alt_ids(winget_id: Option<&str>, name: &str) -> AltIds {
    let lname = name.to_lowercase();
    let row = ALT_TABLE.iter().find(|(key, _, _)| match key.strip_prefix("name:") {
        Some(n) => name_matches(&lname, &n.to_lowercase()),
        None => winget_id.is_some_and(|w| w.eq_ignore_ascii_case(key)),
    });
    row.map_or_else(AltIds::default, |(_, s, c)| AltIds { scoop: s.map(String::from), choco: c.map(String::from) })
}

// ---- Local manager lists (what the old system itself installed with scoop / choco) -----------

/// Parses `scoop export` style output or `scoop list` rows: the first word of each row that looks
/// like a package name. Header, separator and blank lines are ignored.
pub fn parse_scoop_list(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(['-', '=']) && !l.ends_with(':'))
        .filter_map(|l| l.split_whitespace().next())
        .filter(|w| !matches!(*w, "Name" | "Installed" | "Name:") && is_valid_scoop_id(w))
        .map(String::from)
        .collect()
}

/// Parses `choco list --local-only --limit-output` (`name|version` per line).
pub fn parse_choco_list(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.trim().split('|').next())
        .filter(|n| is_valid_choco_id(n))
        .map(String::from)
        .collect()
}

/// Lower-cased name without spaces and punctuation, to compare a display name with a package id.
fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()
}

/// Package ids of the installed packages that match `name` by squashed name. An app that the
/// old system had installed through scoop/choco must be reinstalled the same way.
pub fn match_local(name: &str, scoop: &[String], choco: &[String]) -> AltIds {
    let key = squash(name);
    let find = |list: &[String]| {
        if key.len() < 3 {
            return None;
        }
        list.iter().find(|id| squash(id.rsplit('/').next().unwrap_or(id)) == key).cloned()
    };
    AltIds { scoop: find(scoop), choco: find(choco) }
}

struct LocalLists {
    scoop: Vec<String>,
    choco: Vec<String>,
}

fn local_lists() -> &'static LocalLists {
    static LISTS: OnceLock<LocalLists> = OnceLock::new();
    LISTS.get_or_init(|| {
        let run = |program: &str, args: &[&str]| {
            crate::restore::hidden_command(program)
                .args(args)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default()
        };
        // Both are read-only queries; a missing manager just yields an empty list.
        LocalLists {
            scoop: parse_scoop_list(&run("scoop", &["list"])),
            choco: parse_choco_list(&run("choco", &["list", "--local-only", "--limit-output"])),
        }
    })
}

/// Scan-time resolution: static table first, then packages the old system had installed with
/// scoop / choco (read once per run).
pub fn resolve_alt_ids(winget_id: Option<&str>, name: &str) -> AltIds {
    let mut ids = static_alt_ids(winget_id, name);
    if ids.scoop.is_none() || ids.choco.is_none() {
        let l = local_lists();
        let local = match_local(name, &l.scoop, &l.choco);
        ids.scoop = ids.scoop.or(local.scoop);
        ids.choco = ids.choco.or(local.choco);
    }
    ids
}

/// The source tag for an app and the ids behind it.
pub fn resolve(winget_id: Option<&str>, name: &str) -> (InstallSource, AltIds) {
    let alt = resolve_alt_ids(winget_id, name);
    let spec = InstallSpec { winget: winget_id.map(String::from), scoop: alt.scoop.clone(), choco: alt.choco.clone(), direct: None };
    (spec.primary(), alt)
}

// ---- Validation ----------------------------------------------------------------------------

/// `name`, `bucket/name` or `name@version`: never something a CLI could read as an option.
pub fn is_valid_scoop_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | '@' | '+'))
        && !id.contains("..")
}

pub fn is_valid_choco_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
}

/// `https://` only, a plain host, no credentials or whitespace, and an installer file name.
pub fn is_safe_direct_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let (host_port, path) = rest.split_once('/').unwrap_or((rest, ""));
    let path_only = path.split(['?', '#']).next().unwrap_or("").to_lowercase();
    !url.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '^' | '|' | '\\'))
        && url.len() <= 2048
        && !host_port.is_empty()
        && !host_port.contains('@')
        && host_port.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
        && (path_only.ends_with(".exe") || path_only.ends_with(".msi"))
}

/// Silent switches like `/S`, `/VERYSILENT /NORESTART`, `/qn ALLUSERS=1`: letters, digits and a few
/// separators, never a shell metacharacter.
pub fn is_safe_silent_args(args: &str) -> bool {
    args.len() <= 256 && args.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '/' | '-' | '_' | '=' | '.' | ',' | ':'))
}

/// A direct installer needs a safe URL and safe switches.
pub fn validate_direct(d: &Direct) -> Result<(), String> {
    if !is_safe_direct_url(&d.url) {
        return Err("direct_url must be an https:// link to a .exe or .msi file".into());
    }
    if d.silent_args.as_deref().is_some_and(|a| !is_safe_silent_args(a)) {
        return Err("silent_args may only contain letters, digits, spaces and / - _ = . , :".into());
    }
    Ok(())
}

// ---- Command builders ----------------------------------------------------------------------

/// `scoop install <ids>`; `None` for an empty or unsafe list.
pub fn scoop_install_args(ids: &[String]) -> Option<Vec<String>> {
    if ids.is_empty() || !ids.iter().all(|i| is_valid_scoop_id(i)) {
        return None;
    }
    Some(["install"].iter().map(|s| s.to_string()).chain(ids.iter().cloned()).collect())
}

/// `choco install <id> -y --no-progress` (one package: chocolatey reports a single exit code).
pub fn choco_install_args(id: &str) -> Option<Vec<String>> {
    is_valid_choco_id(id).then(|| ["install", id, "-y", "--no-progress"].iter().map(|s| s.to_string()).collect())
}

/// Exit-code and text classification shared by scoop and chocolatey.
pub fn classify_generic(pm: Pm, code: Option<i32>, output: &str) -> (InstallStatus, String) {
    let lower = output.to_lowercase();
    let last = output
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|l| l.chars().any(|c| c.is_alphanumeric()))
        .last()
        .unwrap_or("")
        .chars()
        .take(300)
        .collect::<String>();
    let status = match code {
        _ if lower.contains("already installed") => InstallStatus::AlreadyInstalled,
        _ if lower.contains("couldn't find manifest") || lower.contains("could not find manifest") => InstallStatus::NotFound,
        _ if lower.contains("not found") && lower.contains("package") => InstallStatus::NotFound,
        _ if (pm == Pm::Choco && code == Some(1641)) || code == Some(3010) => InstallStatus::RebootRequired,
        Some(0) => InstallStatus::Installed,
        _ => InstallStatus::Failed,
    };
    let detail = match (status, code) {
        (InstallStatus::Failed, Some(c)) => format!("exit code {c}: {last}"),
        _ => last,
    };
    (status, detail)
}

/// Script run by `powershell -Command` for a direct installer. URL and switches arrive through
/// environment variables, never spliced into the script text.
pub const DIRECT_SCRIPT: &str = "$ErrorActionPreference='Stop'; \
$u=$env:PRE_DIRECT_URL; $a=$env:PRE_DIRECT_ARGS; \
$ext=[IO.Path]::GetExtension(([Uri]$u).AbsolutePath).ToLower(); \
$f=Join-Path ([IO.Path]::GetTempPath()) ('pre-direct-'+[Guid]::NewGuid().ToString('N')+$ext); \
try { Invoke-WebRequest -UseBasicParsing -Uri $u -OutFile $f; \
if ($ext -eq '.msi') { $p=Start-Process msiexec.exe -ArgumentList ('/i \"'+$f+'\" '+$(if($a){$a}else{'/qn /norestart'})) -Wait -PassThru } \
else { if ($a) { $p=Start-Process $f -ArgumentList $a -Wait -PassThru } else { $p=Start-Process $f -Wait -PassThru } }; \
exit $p.ExitCode } finally { Remove-Item $f -Force -ErrorAction SilentlyContinue }";

/// `exit 0` and 3010 (reboot) count as installed; everything else is a failure.
pub fn classify_direct(code: Option<i32>, output: &str) -> (InstallStatus, String) {
    match code {
        Some(0) => (InstallStatus::Installed, "installed from the recorded direct download".into()),
        Some(3010 | 1641) => (InstallStatus::RebootRequired, "installed from the recorded direct download".into()),
        Some(c) => (InstallStatus::Failed, format!("the direct installer exited with code {c}. {}", output.trim().chars().take(200).collect::<String>())),
        None => (InstallStatus::Failed, "the direct installer did not finish".into()),
    }
}

// ---- Real bindings (never run by tests) ------------------------------------------------------

use std::sync::atomic::{AtomicBool, Ordering};

static BOOTSTRAP_SCOOP: AtomicBool = AtomicBool::new(false);

/// Lets the chain install Scoop itself when it is missing (opt-in: `--install-scoop` or the restore
/// option). Without it a missing manager is reported and the next source is tried.
pub fn set_bootstrap_scoop(on: bool) {
    BOOTSTRAP_SCOOP.store(on, Ordering::Relaxed);
}

const SCOOP_BUCKETS: &[&str] = &["main", "extras", "versions", "nerd-fonts", "java"];

fn scoop_program() -> Option<String> {
    let works = |p: &str| crate::restore::hidden_command(p).arg("--version").output().is_ok_and(|o| o.status.success());
    if works("scoop") {
        return Some("scoop".into());
    }
    let shim = std::env::var("USERPROFILE").ok().map(|u| format!(r"{u}\scoop\shims\scoop.cmd")).filter(|p| std::path::Path::new(p).is_file())?;
    works(&shim).then_some(shim)
}

fn run_text(program: &str, args: &[String]) -> (Option<i32>, String) {
    match crate::restore::hidden_command(program).args(args).output() {
        Ok(o) => (o.status.code(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)),
        Err(e) => (None, format!("could not start {program}: {e}")),
    }
}

fn bootstrap_scoop() -> Result<String, String> {
    let script = "iex \"& {$(irm get.scoop.sh)} -RunAsAdmin\"";
    let args: Vec<String> = ["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", script].iter().map(|s| s.to_string()).collect();
    let (code, out) = run_text("powershell", &args);
    if code == Some(0) {
        scoop_program().ok_or_else(|| "Scoop was installed but cannot be found".into())
    } else {
        Err(format!("Scoop could not be installed: {}", out.trim().chars().take(200).collect::<String>()))
    }
}

/// One `scoop install` per id, adding the bucket first when the id names one.
pub fn install_scoop(ids: &[String]) -> Vec<(InstallStatus, String)> {
    let fail_all = |why: String| ids.iter().map(|_| (InstallStatus::Failed, why.clone())).collect::<Vec<_>>();
    if scoop_install_args(ids).is_none() {
        return fail_all("not a valid scoop package id".into());
    }
    let program = match scoop_program() {
        Some(p) => p,
        None if BOOTSTRAP_SCOOP.load(Ordering::Relaxed) => match bootstrap_scoop() {
            Ok(p) => p,
            Err(e) => return fail_all(e),
        },
        None => return ids.iter().map(|_| (InstallStatus::NotFound, "Scoop is not installed (start with --install-scoop to let PRE install it)".into())).collect(),
    };
    ids.iter()
        .map(|id| {
            if let Some((bucket, _)) = id.split_once('/') {
                if !SCOOP_BUCKETS.contains(&bucket) {
                    return (InstallStatus::Failed, format!("unknown scoop bucket {bucket:?}"));
                }
                if bucket != "main" {
                    // git is needed to add a bucket; both steps are best effort, the install reports the result.
                    let _ = run_text(&program, &["install".into(), "git".into()]);
                    let _ = run_text(&program, &["bucket".into(), "add".into(), bucket.into()]);
                }
            }
            let args = scoop_install_args(std::slice::from_ref(id)).expect("validated above");
            let (code, out) = run_text(&program, &args);
            classify_generic(Pm::Scoop, code, &out)
        })
        .collect()
}

/// One `choco install` per id; only when chocolatey is already on the machine.
pub fn install_choco(ids: &[String]) -> Vec<(InstallStatus, String)> {
    let present = crate::restore::hidden_command("choco").arg("--version").output().is_ok_and(|o| o.status.success());
    ids.iter()
        .map(|id| match (present, choco_install_args(id)) {
            (false, _) => (InstallStatus::NotFound, "Chocolatey is not installed on this system".into()),
            (_, None) => (InstallStatus::Failed, "not a valid chocolatey package id".into()),
            (true, Some(args)) => {
                let (code, out) = run_text("choco", &args);
                classify_generic(Pm::Choco, code, &out)
            }
        })
        .collect()
}

/// Downloads and runs a recorded installer. URL and switches are validated and passed through
/// environment variables, never put into the script text.
pub fn install_direct_real(url: &str, silent_args: Option<&str>) -> (InstallStatus, String) {
    let direct = Direct { url: url.to_string(), silent_args: silent_args.map(String::from) };
    if let Err(e) = validate_direct(&direct) {
        return (InstallStatus::Failed, e);
    }
    let mut cmd = crate::restore::hidden_command("powershell");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", DIRECT_SCRIPT])
        .env("PRE_DIRECT_URL", url)
        .env("PRE_DIRECT_ARGS", silent_args.unwrap_or(""));
    match cmd.output() {
        Ok(o) => classify_direct(o.status.code(), &(String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))),
        Err(e) => (InstallStatus::Failed, format!("could not start powershell: {e}")),
    }
}

// ---- The chain -----------------------------------------------------------------------------

/// What one app's chain run produced.
#[derive(Debug, Clone, PartialEq)]
pub struct ChainResult {
    pub status: InstallStatus,
    /// Which source finally installed it (`None` when nothing did).
    pub via: Option<InstallSource>,
    /// Every attempt, in order: `winget: not found; scoop: installed`.
    pub detail: String,
}

fn is_success(s: InstallStatus) -> bool {
    matches!(s, InstallStatus::Installed | InstallStatus::AlreadyInstalled | InstallStatus::RebootRequired)
}

/// Runs the steps after the one at `start`: the remaining package managers, then the direct installer.
/// `first` is the result of the step that already ran (so retry logic around it stays unchanged).
pub fn continue_chain(installer: &dyn Installer, spec: &InstallSpec, done: usize, first: (InstallStatus, String)) -> ChainResult {
    let steps = spec.steps();
    let mut notes = Vec::new();
    // NotFound everywhere is "nothing to install here" (no retries); any real failure may be transient.
    let mut any_failed = false;
    // With a single attempt the manager's own message is reported unchanged.
    let mut raws: Vec<String> = Vec::new();
    let label = |pm: Pm| match pm {
        Pm::Winget => "winget",
        Pm::Scoop => "scoop",
        Pm::Choco => "chocolatey",
        _ => "package manager",
    };
    let source = |pm: Pm| match pm {
        Pm::Scoop => InstallSource::Scoop,
        Pm::Choco => InstallSource::Choco,
        _ => InstallSource::Winget,
    };
    if let Some((pm, _)) = steps.get(done.saturating_sub(1)).filter(|_| done > 0) {
        if is_success(first.0) {
            return ChainResult { status: first.0, via: Some(source(*pm)), detail: first.1 };
        }
        any_failed |= first.0 == InstallStatus::Failed;
        raws.push(first.1.clone());
        notes.push(format!("{}: {}", label(*pm), short(&first)));
    }
    for (pm, id) in steps.iter().skip(done) {
        let r = installer.install_batch(*pm, std::slice::from_ref(id)).pop().unwrap_or((InstallStatus::Failed, "no result".into()));
        if is_success(r.0) {
            notes.push(format!("{}: {}", label(*pm), short(&r)));
            return ChainResult { status: r.0, via: Some(source(*pm)), detail: notes.join("; ") };
        }
        any_failed |= r.0 == InstallStatus::Failed;
        raws.push(r.1.clone());
        notes.push(format!("{}: {}", label(*pm), short(&r)));
    }
    if let Some(d) = &spec.direct {
        let r = match validate_direct(d) {
            Ok(()) => installer.install_direct(&d.url, d.silent_args.as_deref()),
            Err(e) => (InstallStatus::Failed, e),
        };
        any_failed |= r.0 == InstallStatus::Failed;
        raws.push(r.1.clone());
        notes.push(format!("direct download: {}", short(&r)));
        if is_success(r.0) {
            return ChainResult { status: r.0, via: Some(InstallSource::Direct), detail: notes.join("; ") };
        }
    }
    let status = if any_failed { InstallStatus::Failed } else { InstallStatus::NotFound };
    let detail = if raws.len() == 1 { raws.remove(0) } else { notes.join("; ") };
    ChainResult { status, via: None, detail }
}

fn short(r: &(InstallStatus, String)) -> String {
    let word = match r.0 {
        InstallStatus::Installed => "installed",
        InstallStatus::AlreadyInstalled => "already installed",
        InstallStatus::RebootRequired => "installed (reboot required)",
        InstallStatus::NotFound => "not found",
        InstallStatus::Failed => "failed",
        InstallStatus::Planned => "planned",
        InstallStatus::Skipped => "skipped",
        InstallStatus::Portable => "portable",
    };
    if r.1.is_empty() { word.into() } else { format!("{word} ({})", r.1.chars().take(120).collect::<String>()) }
}

/// Runs the whole chain from the start (used where there is no retry layer around the first step).
pub fn run_chain(installer: &dyn Installer, spec: &InstallSpec) -> ChainResult {
    let steps = spec.steps();
    let Some((pm, id)) = steps.first() else {
        return continue_chain(installer, spec, 0, (InstallStatus::NotFound, String::new()));
    };
    let first = installer.install_batch(*pm, std::slice::from_ref(id)).pop().unwrap_or((InstallStatus::Failed, "no result".into()));
    continue_chain(installer, spec, 1, first)
}

// ---- Manual list ---------------------------------------------------------------------------

/// An app that could not be installed automatically, with what the person can do about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManualItem {
    pub name: String,
    pub reason: String,
    /// A hint for the manual install, such as the package ids that were tried.
    pub hint: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake {
        calls: RefCell<Vec<String>>,
        /// (pm, id) -> result; anything else is NotFound.
        results: Vec<((Pm, &'static str), (InstallStatus, &'static str))>,
        direct: Option<(InstallStatus, &'static str)>,
    }

    impl Installer for Fake {
        fn version(&self) -> Result<String, String> {
            Ok("fake".into())
        }
        fn install(&self, id: &str) -> (InstallStatus, String) {
            self.install_batch(Pm::Winget, &[id.to_string()]).remove(0)
        }
        fn install_batch(&self, pm: Pm, ids: &[String]) -> Vec<(InstallStatus, String)> {
            ids.iter()
                .map(|id| {
                    self.calls.borrow_mut().push(format!("{pm:?} {id}"));
                    self.results
                        .iter()
                        .find(|((p, i), _)| *p == pm && i.eq_ignore_ascii_case(id))
                        .map_or((InstallStatus::NotFound, String::new()), |(_, (s, d))| (*s, d.to_string()))
                })
                .collect()
        }
        fn install_direct(&self, url: &str, _args: Option<&str>) -> (InstallStatus, String) {
            self.calls.borrow_mut().push(format!("direct {url}"));
            self.direct.map_or((InstallStatus::Failed, "no".into()), |(s, d)| (s, d.to_string()))
        }
    }

    fn spec() -> InstallSpec {
        InstallSpec { winget: Some("A.B".into()), scoop: Some("extras/ab".into()), choco: Some("ab".into()), direct: None }
    }

    #[test]
    fn primary_prefers_winget_then_scoop_then_choco() {
        assert_eq!(spec().primary(), InstallSource::Winget);
        assert_eq!(InstallSpec { scoop: Some("x".into()), choco: Some("y".into()), ..Default::default() }.primary(), InstallSource::Scoop);
        assert_eq!(InstallSpec { choco: Some("y".into()), ..Default::default() }.primary(), InstallSource::Choco);
        assert_eq!(InstallSpec::default().primary(), InstallSource::Manual);
    }

    #[test]
    fn winget_success_stops_the_chain() {
        let f = Fake { results: vec![((Pm::Winget, "A.B"), (InstallStatus::Installed, "ok"))], ..Default::default() };
        let r = run_chain(&f, &spec());
        assert_eq!((r.status, r.via), (InstallStatus::Installed, Some(InstallSource::Winget)));
        assert_eq!(*f.calls.borrow(), ["Winget A.B"]);
    }

    #[test]
    fn not_found_in_winget_falls_back_to_scoop_then_choco() {
        let f = Fake { results: vec![((Pm::Choco, "ab"), (InstallStatus::Installed, "done"))], ..Default::default() };
        let r = run_chain(&f, &spec());
        assert_eq!((r.status, r.via), (InstallStatus::Installed, Some(InstallSource::Choco)));
        assert_eq!(*f.calls.borrow(), ["Winget A.B", "Scoop extras/ab", "Choco ab"]);
        assert!(r.detail.starts_with("winget: not found; scoop: not found; chocolatey: installed"), "{}", r.detail);
    }

    #[test]
    fn continue_chain_does_not_repeat_the_step_that_already_ran() {
        let f = Fake { results: vec![((Pm::Scoop, "extras/ab"), (InstallStatus::Installed, ""))], ..Default::default() };
        let r = continue_chain(&f, &spec(), 1, (InstallStatus::Failed, "boom".into()));
        assert_eq!(r.via, Some(InstallSource::Scoop));
        assert_eq!(*f.calls.borrow(), ["Scoop extras/ab"]);
        assert!(r.detail.starts_with("winget: failed (boom)"), "{}", r.detail);
    }

    #[test]
    fn everything_failing_keeps_every_reason_and_uses_the_direct_download_last() {
        let mut s = spec();
        s.direct = Some(Direct { url: "https://example.com/setup.exe".into(), silent_args: Some("/S".into()) });
        let f = Fake { direct: Some((InstallStatus::Installed, "ok")), ..Default::default() };
        let r = run_chain(&f, &s);
        assert_eq!(r.status, InstallStatus::Installed);
        assert_eq!(f.calls.borrow().last().unwrap(), "direct https://example.com/setup.exe");

        let f = Fake::default();
        let r = run_chain(&f, &spec());
        assert_eq!((r.status, r.via), (InstallStatus::NotFound, None)); // nobody has it: no retries
        assert!(r.detail.contains("winget") && r.detail.contains("scoop") && r.detail.contains("chocolatey"));
        let f = Fake { results: vec![((Pm::Scoop, "extras/ab"), (InstallStatus::Failed, "net"))], ..Default::default() };
        assert_eq!(run_chain(&f, &spec()).status, InstallStatus::Failed); // a real failure may be transient
    }

    #[test]
    fn an_unsafe_direct_download_is_refused_not_run() {
        let mut s = InstallSpec::default();
        s.direct = Some(Direct { url: "http://example.com/a.exe".into(), silent_args: None });
        let f = Fake { direct: Some((InstallStatus::Installed, "ok")), ..Default::default() };
        let r = run_chain(&f, &s);
        assert_eq!(r.status, InstallStatus::Failed);
        assert!(f.calls.borrow().is_empty());
    }

    #[test]
    fn nothing_known_is_not_found_and_runs_nothing() {
        let f = Fake::default();
        let r = run_chain(&f, &InstallSpec::default());
        assert_eq!(r.status, InstallStatus::NotFound);
        assert!(f.calls.borrow().is_empty());
    }

    #[test]
    fn ids_and_urls_are_validated() {
        assert!(is_valid_scoop_id("extras/vlc") && is_valid_scoop_id("git@2.4") && !is_valid_scoop_id("-x") && !is_valid_scoop_id("a b") && !is_valid_scoop_id("a/../b"));
        assert!(is_valid_choco_id("notepadplusplus") && !is_valid_choco_id("a/b") && !is_valid_choco_id("--source=evil"));
        assert!(is_safe_direct_url("https://dl.example.com/x/setup.exe?id=1"));
        for bad in ["http://a.com/x.exe", "https://a.com/x.zip", "https://u:p@a.com/x.exe", "https://a.com/x.exe\" & calc", "ftp://a.com/x.exe", "https://a.com/"] {
            assert!(!is_safe_direct_url(bad), "{bad}");
        }
        assert!(is_safe_silent_args("/VERYSILENT /NORESTART") && is_safe_silent_args("/qn ALLUSERS=1"));
        assert!(!is_safe_silent_args("/S & calc") && !is_safe_silent_args("/S;x") && !is_safe_silent_args("$(x)"));
    }

    #[test]
    fn command_builders_refuse_unsafe_ids() {
        assert_eq!(scoop_install_args(&["git".into()]).unwrap(), ["install", "git"]);
        assert!(scoop_install_args(&["--global".into()]).is_none() && scoop_install_args(&[]).is_none());
        assert_eq!(choco_install_args("git").unwrap(), ["install", "git", "-y", "--no-progress"]);
        assert!(choco_install_args("-y").is_none());
    }

    #[test]
    fn manager_output_is_classified() {
        assert_eq!(classify_generic(Pm::Scoop, Some(0), "'git' (2.4) was installed successfully!").0, InstallStatus::Installed);
        assert_eq!(classify_generic(Pm::Scoop, Some(0), "'git' (2.4) is already installed.").0, InstallStatus::AlreadyInstalled);
        assert_eq!(classify_generic(Pm::Scoop, Some(1), "Couldn't find manifest for 'nope'.").0, InstallStatus::NotFound);
        assert_eq!(classify_generic(Pm::Choco, Some(1641), "").0, InstallStatus::RebootRequired);
        assert_eq!(classify_generic(Pm::Choco, Some(1), "boom").0, InstallStatus::Failed);
        assert_eq!(classify_direct(Some(0), "").0, InstallStatus::Installed);
        assert_eq!(classify_direct(Some(5), "denied").0, InstallStatus::Failed);
    }

    #[test]
    fn local_lists_are_parsed_and_matched_to_display_names() {
        let scoop = parse_scoop_list("Installed apps:\n\nName   Version Source Updated\n----   ------- ------ -------\ngit    2.4     main   2026\nripgrep 14 main x\n");
        assert_eq!(scoop, ["git", "ripgrep"]);
        let choco = parse_choco_list("chocolatey|2.0\nnotepadplusplus|8.6\n");
        assert_eq!(choco, ["chocolatey", "notepadplusplus"]);
        let m = match_local("Notepad plus plus", &scoop, &choco);
        assert_eq!(m.choco.as_deref(), Some("notepadplusplus")); // equal once spaces are squashed
        let m = match_local("RipGrep", &scoop, &choco);
        assert_eq!(m.scoop.as_deref(), Some("ripgrep"));
        assert_eq!(match_local("ab", &["ab".into()], &[]).scoop, None); // too short to trust
    }

    #[test]
    fn static_table_covers_rule_apps_and_a_few_unpackaged_names() {
        assert_eq!(static_alt_ids(Some("VideoLAN.VLC"), "VLC media player").choco.as_deref(), Some("vlc"));
        assert_eq!(static_alt_ids(None, "Everything 1.4.1").scoop.as_deref(), Some("extras/everything"));
        assert_eq!(static_alt_ids(None, "Everything Else").scoop, None);
        for (_, s, c) in ALT_TABLE {
            assert!(s.is_none_or(is_valid_scoop_id) && c.is_none_or(is_valid_choco_id));
        }
    }
}
