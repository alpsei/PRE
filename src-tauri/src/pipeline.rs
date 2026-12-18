//! The dual-track restore pipeline behind `PRE --auto-restore` (ADL-0013).
//!
//! ```text
//! gate   blake3 of every blob chunk (+ boot snapshot files), in parallel, BEFORE any write.
//!        One damaged chunk aborts the run and is named; nothing has been written, no registry key,
//!        EFI entry or package command has been issued.
//! plan   resolves every target (migrate rules when source OS != target OS) and decodes every blob
//!        that will be written (structure, paths, counts). Still read-only.
//! A      offline, immediate: files/configs -> registry (Windows to Windows only) -> boot guard.
//! B      online: poll the network every 3 s (forever, never failing while offline), then install
//!        packages in batches and VS Code extensions by validated id, with retries.
//! ```
//! Everything that touches the machine is behind a trait ([`Installer`], [`ExtensionInstaller`],
//! [`NetProbe`], [`Clock`], [`BootOps`], [`RegistryOps`], [`TargetFs`]); the unit tests use mocks and
//! `tempfile` directories only. `dry_run` changes nothing and does not wait for the network.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Serialize;

use crate::boot_guard::recover::{self, RecoverOptions, RecoveryReport};
use crate::boot_guard::snapshot as boot_snapshot;
use crate::boot_guard::{BootOps, SNAPSHOT_FILE};
use crate::compressor::{self, CANCELLED};
use crate::manifest::{BackupManifest, BlobPart, MANIFEST_VERSION_BUNDLE};
use crate::migrate::extensions::valid_extension_id;
use crate::migrate::packages::{Class, LinuxPm, PackageMap, Pm, Target};
use crate::migrate::paths::{self, CrossOs, LinuxFlavor, Os, WindowsEnv};
use crate::models::{InstallStatus, SkippedFile};
use crate::recovery::{bundle, integrity};
use crate::registry::{self, RegistryEntry, RegistryOps};
use crate::pkgsource::{self, InstallSpec, ManualItem};
use crate::restore::{self, Installer};

/// How often the offline poller probes the network.
pub const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// Progress events during a copy are at most this far apart.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
/// Cap on an `extensions.json` read out of a blob.
const MAX_EXTENSIONS_JSON: u64 = 8 * 1024 * 1024;
const VSCODE_WINGET_ID: &str = "Microsoft.VisualStudioCode";

// ---- Seams to the machine -------------------------------------------------------------

/// "Is the internet reachable right now?" The real one tries TCP connections; tests script it.
pub trait NetProbe {
    fn online(&self) -> bool;
}

/// Time source and sleeper, so tests never wait.
pub trait Clock {
    /// Monotonic time since an arbitrary start.
    fn now(&self) -> Duration;
    /// Sleeps `d`, returning early when `cancel` is set.
    fn sleep(&self, d: Duration, cancel: &AtomicBool);
}

/// Installs one VS Code extension by id (`publisher.name`; already validated by the pipeline).
pub trait ExtensionInstaller {
    fn install(&self, id: &str) -> (InstallStatus, String);
}

/// Ownership and permissions of what a restore wrote into a Linux home. Windows uses [`NoopFs`].
pub trait TargetFs {
    /// Gives the target user ownership of `target` (recursively) and of every folder between
    /// `home` (exclusive) and `target` that the restore may have created as root.
    fn adopt(&self, home: &Path, target: &Path) -> Result<(), String>;
    /// `dir` becomes mode 700 and everything inside 600 (700 for sub-folders).
    fn secure_ssh(&self, dir: &Path) -> Result<(), String>;
}

pub struct NoopFs;

impl TargetFs for NoopFs {
    fn adopt(&self, _home: &Path, _target: &Path) -> Result<(), String> {
        Ok(())
    }
    fn secure_ssh(&self, _dir: &Path) -> Result<(), String> {
        Ok(())
    }
}

/// Per-item switches the user can flip while Track B runs (the wizard's Skip and Retry buttons).
/// Items are identified by the label that telemetry reports as `item`.
#[derive(Default)]
pub struct Controls {
    skipped: std::sync::Mutex<std::collections::HashSet<String>>,
    retry_now: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl Controls {
    /// The item will not be installed (or retried any more); it is reported as skipped.
    pub fn skip(&self, label: &str) {
        self.skipped.lock().expect("controls lock").insert(label.to_string());
    }

    /// While the item is waiting to retry: skip the pause and grant one more attempt.
    pub fn retry_now(&self, label: &str) {
        self.retry_now.lock().expect("controls lock").insert(label.to_string());
    }

    fn is_skipped(&self, label: &str) -> bool {
        self.skipped.lock().expect("controls lock").contains(label)
    }

    fn take_retry(&self, label: &str) -> bool {
        self.retry_now.lock().expect("controls lock").remove(label)
    }
}

pub struct Deps<'a> {
    pub controls: &'a Controls,
    pub installer: &'a dyn Installer,
    pub extensions: &'a dyn ExtensionInstaller,
    pub net: &'a dyn NetProbe,
    pub clock: &'a dyn Clock,
    /// `None` where no boot implementation exists (Linux, until Phase B): boot recovery is skipped.
    pub boot: Option<&'a dyn BootOps>,
    pub registry: &'a dyn RegistryOps,
    pub fs: &'a dyn TargetFs,
}

/// The machine being restored onto.
#[derive(Debug, Clone)]
pub struct TargetEnv {
    pub os: Os,
    /// `/home/<user>` (Linux); files are only ever written below it.
    pub linux_home: Option<String>,
    /// Native package manager of this distribution; `None` = could not be detected.
    pub linux_pm: Option<LinuxPm>,
    /// Flatpak is installed, so it can serve as a fallback.
    pub flatpak: bool,
    /// Snap is installed.
    pub snap: bool,
}

impl TargetEnv {
    pub fn windows() -> Self {
        TargetEnv { os: Os::Windows, linux_home: None, linux_pm: None, flatpak: false, snap: false }
    }
}

pub struct PipelineOptions {
    pub bundle_dir: PathBuf,
    pub dry_run: bool,
    pub target: TargetEnv,
    /// Write everything below this folder instead of the real locations (mock restores).
    pub sandbox_root: Option<PathBuf>,
    /// Unattended restores keep files that already exist on the new system.
    pub overwrite_existing: bool,
    /// `/etc/fstab` of the running Linux system, for the ESP UUID fix.
    pub fstab_path: Option<PathBuf>,
    pub poll_interval: Duration,
    /// Attempts per package or extension (the first one included).
    pub max_attempts: u32,
    pub retry_backoff: Duration,
}

impl PipelineOptions {
    pub fn new(bundle_dir: PathBuf, target: TargetEnv) -> Self {
        PipelineOptions {
            bundle_dir,
            dry_run: false,
            target,
            sandbox_root: None,
            overwrite_existing: false,
            fstab_path: None,
            poll_interval: POLL_INTERVAL,
            max_attempts: 3,
            retry_backoff: Duration::from_secs(5),
        }
    }
}

// ---- Telemetry ----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Track {
    Gate,
    A,
    B,
    /// Building a backup bundle (the wizard's build step).
    Build,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Verify,
    Files,
    Registry,
    BootGuard,
    WaitNetwork,
    Packages,
    Extensions,
    Finished,
    Compress,
    VerifyBundle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Started,
    Progress,
    Done,
    Skipped,
    Retrying,
    Failed,
    Waiting,
    Planned,
}

/// Attached to the boot-guard event when the EFI partition's UUID changed, so the wizard can show
/// the rescue instructions while Track B is still waiting for the network.
#[derive(Debug, Clone, Serialize)]
pub struct RescueInfo {
    pub old_uuid: Option<String>,
    pub new_uuid: Option<String>,
    /// `boot_guardix_fstab_uuid.sh` inside the bundle.
    pub script_path: Option<String>,
}

/// One real-time progress record (one JSON line per event in the headless log).
#[derive(Debug, Clone, Serialize)]
pub struct TelemetryEvent {
    pub track: Track,
    pub stage: Stage,
    pub state: ItemState,
    /// What is being worked on right now.
    pub item: Option<String>,
    pub detail: Option<String>,
    /// `(attempt, max)` while retrying.
    pub attempt: Option<(u32, u32)>,
    /// Items finished / expected in this stage.
    pub done: usize,
    pub total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// Bytes per second since the stage began.
    pub throughput_bps: Option<f64>,
    pub items_per_min: Option<f64>,
    pub eta_secs: Option<u64>,
    pub rescue: Option<RescueInfo>,
}

struct Tel<'a> {
    emit: &'a mut dyn FnMut(TelemetryEvent),
    clock: &'a dyn Clock,
    track: Track,
    stage: Stage,
    began: Duration,
    last_progress: Duration,
    current: Option<String>,
    done: usize,
    total: usize,
    bytes_done: u64,
    bytes_total: u64,
    /// Attached to (and cleared by) the next event.
    rescue: Option<RescueInfo>,
}

impl<'a> Tel<'a> {
    fn new(emit: &'a mut dyn FnMut(TelemetryEvent), clock: &'a dyn Clock) -> Self {
        let now = clock.now();
        Tel { emit, clock, track: Track::Gate, stage: Stage::Verify, began: now, last_progress: now, current: None, done: 0, total: 0, bytes_done: 0, bytes_total: 0, rescue: None }
    }

    /// Starts a stage: counters and the rate clock restart.
    fn begin(&mut self, track: Track, stage: Stage, total: usize, bytes_total: u64) {
        let now = self.clock.now();
        (self.track, self.stage, self.began, self.last_progress) = (track, stage, now, now);
        (self.current, self.done, self.total, self.bytes_done, self.bytes_total) = (None, 0, total, 0, bytes_total);
    }

    fn rates(&self) -> (Option<f64>, Option<f64>, Option<u64>) {
        let secs = self.clock.now().saturating_sub(self.began).as_secs_f64();
        if secs <= 0.0 {
            return (None, None, None);
        }
        let bps = (self.bytes_done > 0).then(|| self.bytes_done as f64 / secs);
        let per_min = (self.done > 0).then(|| self.done as f64 * 60.0 / secs);
        // Multiply before dividing so round numbers stay exact.
        let eta = if self.bytes_done > 0 && self.bytes_total > self.bytes_done {
            Some(((self.bytes_total - self.bytes_done) as f64 * secs / self.bytes_done as f64).ceil() as u64)
        } else if self.done > 0 && self.total > self.done {
            Some(((self.total - self.done) as f64 * secs / self.done as f64).ceil() as u64)
        } else {
            None
        };
        (bps, per_min, eta)
    }

    fn event(&mut self, state: ItemState, item: Option<&str>, detail: Option<&str>, attempt: Option<(u32, u32)>) {
        if let Some(item) = item {
            self.current = Some(item.to_string());
        }
        let (throughput_bps, items_per_min, eta_secs) = self.rates();
        (self.emit)(TelemetryEvent {
            track: self.track,
            stage: self.stage,
            state,
            item: item.map(str::to_string).or_else(|| self.current.clone()),
            detail: detail.map(str::to_string),
            attempt,
            done: self.done,
            total: self.total,
            bytes_done: self.bytes_done,
            bytes_total: self.bytes_total,
            throughput_bps,
            items_per_min,
            eta_secs,
            rescue: self.rescue.take(),
        });
    }

    /// An item reached a final state (done, skipped or failed).
    fn finish_item(&mut self, state: ItemState, item: &str, detail: Option<&str>) {
        self.done += 1;
        self.event(state, Some(item), detail, None);
    }

    fn add_bytes(&mut self, n: u64) {
        self.bytes_done += n;
        let now = self.clock.now();
        if now.saturating_sub(self.last_progress) >= PROGRESS_INTERVAL {
            self.last_progress = now;
            self.event(ItemState::Progress, None, None, None);
        }
    }
}

// ---- Results ------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineError {
    /// Integrity gate or pre-write verification failed. Nothing was written or run.
    Gate(String),
    /// The bundle or the request cannot be used (unreadable manifest, unknown OS, ...).
    Invalid(String),
    Cancelled,
}

impl std::fmt::Display for PipelineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PipelineError::Gate(m) | PipelineError::Invalid(m) => f.write_str(m),
            PipelineError::Cancelled => f.write_str(CANCELLED),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Done,
    Planned,
    Skipped,
    Failed,
}

/// One registry entry, package or extension.
#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub label: String,
    pub status: Status,
    pub detail: String,
    /// Install attempts made (0 when nothing was run).
    pub attempts: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileOutcome {
    pub label: String,
    pub target: String,
    pub status: Status,
    pub files_written: u64,
    pub files_kept: u64,
    /// Entries the cross-OS rules refused (see `skipped`, which lists the first few with reasons).
    pub files_filtered: u64,
    pub detail: String,
    pub skipped: Vec<SkippedFile>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct GateReport {
    pub chunks_verified: usize,
    pub bytes_verified: u64,
    pub boot_files_verified: usize,
    /// A 1.x backup records no checksums; only the zstd checksum and structure checks (plan stage) protect it.
    pub legacy_unchecked: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "result", content = "detail", rename_all = "snake_case")]
pub enum BootOutcome {
    NotInBundle,
    Skipped(String),
    Recovered(RecoveryReport),
    Failed(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct PipelineReport {
    pub dry_run: bool,
    pub source_os: Os,
    pub target_os: Os,
    pub gate: GateReport,
    pub files: Vec<FileOutcome>,
    pub registry: Vec<Outcome>,
    pub boot: BootOutcome,
    pub packages: Vec<Outcome>,
    pub extensions: Vec<Outcome>,
    /// Apps that could not be installed automatically (nothing known, or every source failed).
    pub manual: Vec<ManualItem>,
    pub warnings: Vec<String>,
}

impl PipelineReport {
    pub fn has_failures(&self) -> bool {
        let failed = |o: &[Outcome]| o.iter().any(|o| o.status == Status::Failed);
        self.files.iter().any(|f| f.status == Status::Failed)
            || failed(&self.registry)
            || failed(&self.packages)
            || failed(&self.extensions)
            || matches!(self.boot, BootOutcome::Failed(_))
    }
}

// ---- Entry point --------------------------------------------------------------------------

pub fn run(
    opts: &PipelineOptions,
    deps: &Deps<'_>,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(TelemetryEvent),
) -> Result<PipelineReport, PipelineError> {
    let dir = opts.bundle_dir.as_path();
    let manifest = restore::load_manifest(dir).map_err(PipelineError::Invalid)?;
    let from = source_os(&manifest).map_err(PipelineError::Invalid)?;
    let to = opts.target.os;
    let mut tel = Tel::new(emit, deps.clock);
    let mut warnings = Vec::new();

    // 1. Nothing is written, installed or registered before every chunk matches its blake3.
    let gate = gate(dir, &manifest, cancel, &mut tel)?;
    // 2. Read-only planning and full decode of everything that will be written.
    let plan = plan_files(dir, &manifest, from, opts, cancel, &mut tel, &mut warnings)?;

    let mut report = PipelineReport {
        dry_run: opts.dry_run,
        source_os: from,
        target_os: to,
        gate,
        files: Vec::new(),
        registry: Vec::new(),
        boot: BootOutcome::NotInBundle,
        packages: Vec::new(),
        extensions: Vec::new(),
        manual: Vec::new(),
        warnings,
    };

    // Track A: offline and immediate.
    track_a_files(&plan, opts, deps, cancel, &mut tel, &mut report)?;
    track_a_registry(&manifest.registry, from, opts, deps, cancel, &mut tel, &mut report)?;
    track_a_boot(opts, deps, cancel, &mut tel, &mut report)?;

    // Track B: needs the network.
    let (jobs, mut skipped_pkgs) = plan_packages(&manifest, from, opts, &mut report.warnings);
    let extensions = plan_extensions(dir, &manifest, &mut report.warnings);
    report.packages.append(&mut skipped_pkgs);
    track_b(&jobs, &extensions, opts, deps, cancel, &mut tel, &mut report)?;
    report.manual = manual_items(&report.packages);

    tel.begin(Track::B, Stage::Finished, 0, 0);
    tel.event(ItemState::Done, None, Some(if report.has_failures() { "finished with problems" } else { "finished" }), None);
    Ok(report)
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), PipelineError> {
    if cancel.load(Ordering::Relaxed) { Err(PipelineError::Cancelled) } else { Ok(()) }
}

/// `windows` / `linux` of the machine that made the bundle.
pub fn source_os(m: &BackupManifest) -> Result<Os, String> {
    let family = m.target_os.as_ref().map_or(m.os.as_str(), |t| t.family.as_str());
    match family.to_ascii_lowercase().as_str() {
        "windows" => Ok(Os::Windows),
        "linux" => Ok(Os::Linux),
        other => Err(format!("this backup was made on an unsupported operating system ({other:?})")),
    }
}

// ---- Gate ---------------------------------------------------------------------------------

/// Parallel blake3 over every chunk (blob parts, the bundled agent) and the boot snapshot files.
/// The first damaged file stops the other hashes and is named in the error.
fn gate(dir: &Path, manifest: &BackupManifest, cancel: &AtomicBool, tel: &mut Tel<'_>) -> Result<GateReport, PipelineError> {
    let (files, problems) = bundle::expected_files(dir, manifest);
    let bytes: u64 = files.iter().map(|f| f.size_bytes).sum();
    tel.begin(Track::Gate, Stage::Verify, files.len(), bytes);
    tel.event(ItemState::Started, Some("blake3 verification of every chunk"), None, None);

    let blocked = |why: String| -> PipelineError {
        PipelineError::Gate(format!("Restore aborted, nothing was written or installed:\n{why}"))
    };
    if !problems.is_empty() {
        return Err(blocked(problems.join("\n")));
    }
    match integrity::verify_files_fail_fast(&files, cancel) {
        Ok(None) => {}
        Ok(Some(damaged)) => {
            tel.event(ItemState::Failed, None, Some(&damaged), None);
            return Err(blocked(format!("damaged chunk: {damaged}")));
        }
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Err(PipelineError::Cancelled),
        Err(e) => return Err(blocked(e.to_string())),
    }

    let mut boot_files = 0;
    if boot_snapshot::boot_guard_dir(dir).join(SNAPSHOT_FILE).is_file() {
        let snapshot = boot_snapshot::load_snapshot(dir).map_err(blocked)?;
        boot_snapshot::verify_backup(dir, &snapshot, cancel).map_err(|why| {
            if why == CANCELLED { PipelineError::Cancelled } else { blocked(format!("damaged boot guard file: {why}")) }
        })?;
        boot_files = snapshot.efi_dirs.iter().map(|d| d.files.len()).sum();
    }

    tel.done = files.len();
    tel.bytes_done = bytes;
    let legacy = manifest.manifest_version != MANIFEST_VERSION_BUNDLE;
    let note = if legacy { "legacy backup without checksums; relying on the full decode" } else { "every chunk matches" };
    tel.event(ItemState::Done, None, Some(note), None);
    Ok(GateReport { chunks_verified: files.len(), bytes_verified: bytes, boot_files_verified: boot_files, legacy_unchecked: legacy })
}

// ---- Planning (read-only) -------------------------------------------------------------------

struct FilterSpec {
    only: Vec<String>,
    user_data: bool,
}

struct FileJob {
    label: String,
    blob_file: String,
    parts: Vec<BlobPart>,
    /// Where files go (below the sandbox when one is set).
    target: PathBuf,
    /// The real location, for reports.
    nominal: String,
    from: Os,
    filter: Option<FilterSpec>,
    note: Option<String>,
    file_count: u64,
    original_bytes: u64,
    /// Linux: the user's home and `~/.ssh`, mapped like `target`.
    home: Option<PathBuf>,
    ssh_dir: Option<PathBuf>,
    // Filled in by the decode pass:
    existing: u64,
    filtered: u64,
    skipped: Vec<SkippedFile>,
}

struct FilePlan {
    jobs: Vec<FileJob>,
    /// Cross-OS items that have no equivalent, with the reason.
    skipped: Vec<FileOutcome>,
    blob_dir: PathBuf,
}

fn skipped_item(label: &str, reason: String) -> FileOutcome {
    FileOutcome { label: label.into(), target: String::new(), status: Status::Skipped, files_written: 0, files_kept: 0, files_filtered: 0, detail: reason, skipped: Vec::new() }
}

/// `C:\Users\<name>` of a path, for manifests that did not record `user_profile`.
fn guess_windows_profile(path: &str) -> Option<String> {
    let p = path.replace('/', "\\");
    let mut it = p.split('\\');
    let (drive, users, name) = (it.next()?, it.next()?, it.next()?);
    (drive.len() == 2 && drive.ends_with(':') && users.eq_ignore_ascii_case("users") && !name.is_empty())
        .then(|| format!("{drive}\\{users}\\{name}"))
}

fn custom_template(m: &BackupManifest, from: Os, original: &str) -> Option<String> {
    match from {
        Os::Windows => {
            let profile = m.user_profile.clone().or_else(|| guess_windows_profile(original))?;
            paths::windows_to_template(original, &profile)
        }
        Os::Linux => paths::linux_to_template(original, m.user_profile.as_deref()?),
    }
}

fn windows_env_from_process() -> Result<WindowsEnv, String> {
    let var = |n: &str| std::env::var(n).map_err(|_| format!("%{n}% is not set for this user"));
    Ok(WindowsEnv { appdata: var("APPDATA")?, localappdata: var("LOCALAPPDATA")?, userprofile: var("USERPROFILE")? })
}

/// `/home/bob/.config/x` -> the same below the sandbox; Windows paths use the drive-as-folder layout.
fn place(sandbox: Option<&Path>, nominal: &str, os: Os) -> PathBuf {
    match (sandbox, os) {
        (None, _) => PathBuf::from(nominal),
        (Some(sb), Os::Windows) => restore::sandbox_path(sb, Path::new(nominal)),
        (Some(sb), Os::Linux) => nominal.split('/').filter(|c| !c.is_empty()).fold(sb.to_path_buf(), |p, c| p.join(c)),
    }
}

fn linux_nominal(template: &str, env: &TargetEnv) -> Result<String, String> {
    let home = env.linux_home.as_deref().ok_or("no target user was given (--target-user)")?;
    let path = paths::expand_linux(template, home)?;
    let prefix = format!("{}/", home.trim_end_matches('/'));
    if !path.starts_with(&prefix) || path.len() == prefix.len() {
        return Err(format!("{path} is not inside {home}"));
    }
    Ok(path)
}

/// What one manifest item becomes on this machine.
enum Resolved {
    Write { nominal: String, filter: Option<FilterSpec>, note: Option<String> },
    Skip(String),
}

fn resolve_item(
    m: &BackupManifest,
    from: Os,
    env: &TargetEnv,
    template: Option<&str>,
    original_abs: Option<&str>,
) -> Result<Resolved, String> {
    let to = env.os;
    if from == to {
        // Same OS: exactly the locations the backup came from, moved onto this user's profile.
        let nominal = match (to, template, original_abs) {
            (Os::Windows, Some(t), _) => restore::resolve_template(t)?.to_string_lossy().into_owned(),
            (Os::Windows, None, Some(abs)) => {
                let current = std::env::var_os("USERPROFILE").map(PathBuf::from);
                restore::remap_profile(Path::new(abs), m.user_profile.as_deref(), current.as_deref()).to_string_lossy().into_owned()
            }
            (Os::Linux, Some(t), _) => linux_nominal(t, env)?,
            (Os::Linux, None, Some(abs)) => {
                let tpl = custom_template(m, from, abs).ok_or_else(|| format!("{abs} is outside the user's home"))?;
                linux_nominal(&tpl, env)?
            }
            _ => return Err("item has no path".into()),
        };
        if to == Os::Windows {
            restore::validate_target(Path::new(&nominal))?;
        }
        return Ok(Resolved::Write { nominal, filter: None, note: None });
    }

    // Different OS: only locations with a known equivalent move, and only what `entry_allowed` accepts.
    let template = match template {
        Some(t) => t.to_string(),
        None => match original_abs.and_then(|abs| custom_template(m, from, abs)) {
            Some(t) => t,
            None => return Ok(Resolved::Skip("outside the user profile; there is no equivalent location on the other operating system".into())),
        },
    };
    match paths::translate_with(from, to, &template, LinuxFlavor::Native) {
        CrossOs::SkipCrossOs { reason } => Ok(Resolved::Skip(reason)),
        CrossOs::Migrate { target, only, note, user_data } => {
            let nominal = match to {
                Os::Linux => linux_nominal(&target, env)?,
                Os::Windows => {
                    let expanded = paths::expand_windows(&target, &windows_env_from_process()?)?;
                    restore::validate_target(Path::new(&expanded))?;
                    expanded
                }
            };
            Ok(Resolved::Write { nominal, filter: Some(FilterSpec { only, user_data }), note })
        }
    }
}

/// The safety guard for a restore target: the path the manifest names and the place it really lands
/// (sandbox included), both with `..` and symlinks resolved. Windows targets have their own rules
/// (`restore::validate_target`).
fn guard_target(os: Os, nominal: &str, target: &Path) -> Result<(), String> {
    if os != Os::Linux {
        return Ok(());
    }
    crate::safety_guard::check(Path::new(nominal)).map_err(|v| v.to_string())?;
    crate::safety_guard::check(target).map_err(|v| v.to_string())
}

fn entry_filter(job: &FileJob) -> impl Fn(&str) -> Result<(), String> + '_ {
    move |rel: &str| match &job.filter {
        Some(spec) => paths::entry_allowed(job.from, spec.user_data, &spec.only, rel),
        None => Ok(()),
    }
}

fn plan_files(
    dir: &Path,
    m: &BackupManifest,
    from: Os,
    opts: &PipelineOptions,
    cancel: &AtomicBool,
    tel: &mut Tel<'_>,
    warnings: &mut Vec<String>,
) -> Result<FilePlan, PipelineError> {
    let blob_dir = bundle::blob_root(dir);
    let env = &opts.target;
    let sandbox = opts.sandbox_root.as_deref();
    let mut plan = FilePlan { jobs: Vec::new(), skipped: Vec::new(), blob_dir: blob_dir.clone() };
    let mut problems: Vec<String> = Vec::new();

    let items = m
        .apps
        .iter()
        .filter_map(|a| Some((a.name.clone(), a.blob_file.as_deref()?, a.config_path.as_deref(), None, &a.stats)))
        .chain(m.custom_paths.iter().map(|c| (c.original_path.clone(), c.blob_file.as_str(), None, Some(c.original_path.as_str()), &c.stats)));
    for (label, blob, template, original, stats) in items {
        if !restore::is_plain_blob_name(blob) {
            problems.push(format!("{label}: invalid blob file name {blob:?}"));
            continue;
        }
        if let Err(e) = restore::validate_parts(blob, &stats.blob_parts) {
            problems.push(format!("{label}: {e}"));
            continue;
        }
        if let Some(p) = restore::check_blob_files(&blob_dir, blob, &stats.blob_parts) {
            problems.push(format!("{label}: {p}"));
            continue;
        }
        match resolve_item(m, from, env, template, original) {
            Err(e) => problems.push(format!("{label}: {e}")),
            Ok(Resolved::Skip(reason)) => plan.skipped.push(skipped_item(&label, reason)),
            Ok(Resolved::Write { nominal, filter, note }) => {
                let target = place(sandbox, &nominal, env.os);
                // Never write onto the boot, mount or kernel paths, whatever the manifest says (ADL-0016).
                if let Err(e) = guard_target(env.os, &nominal, &target) {
                    problems.push(format!("{label}: {e}"));
                    continue;
                }
                let (home, ssh_dir) = match (env.os, env.linux_home.as_deref()) {
                    (Os::Linux, Some(h)) => {
                        let ssh = format!("{}/.ssh", h.trim_end_matches('/'));
                        let in_ssh = nominal == ssh || nominal.starts_with(&format!("{ssh}/"));
                        (Some(place(sandbox, h, Os::Linux)), in_ssh.then(|| place(sandbox, &ssh, Os::Linux)))
                    }
                    _ => (None, None),
                };
                plan.jobs.push(FileJob {
                    label,
                    blob_file: blob.to_string(),
                    parts: stats.blob_parts.clone(),
                    target,
                    nominal,
                    from,
                    filter,
                    note,
                    file_count: stats.file_count,
                    original_bytes: stats.original_size_bytes,
                    home,
                    ssh_dir,
                    existing: 0,
                    filtered: 0,
                    skipped: Vec::new(),
                });
            }
        }
    }

    // Full decode of every blob that will be written: structure, entry paths, counts.
    let bytes_total: u64 = plan.jobs.iter().map(|j| j.original_bytes).sum();
    tel.begin(Track::Gate, Stage::Verify, plan.jobs.len(), bytes_total);
    for job in &mut plan.jobs {
        check_cancel(cancel)?;
        tel.event(ItemState::Started, Some(&format!("decode check: {}", job.label)), None, None);
        let blob_paths = compressor::part_paths(&blob_dir, &job.blob_file, &job.parts);
        let checked = {
            let filter = entry_filter(job);
            compressor::verify_blob_filtered(&blob_paths, Some(&job.target), &filter, cancel, &mut |n| tel.add_bytes(n))
        };
        match checked {
            Ok((s, skipped)) if s.files == job.file_count && s.bytes == job.original_bytes => {
                (job.existing, job.filtered, job.skipped) = (s.existing, s.filtered, skipped);
            }
            Ok((s, _)) => problems.push(format!(
                "{}: blob holds {} files / {} bytes but the manifest expects {} / {}",
                job.label, s.files, s.bytes, job.file_count, job.original_bytes
            )),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Err(PipelineError::Cancelled),
            Err(e) => problems.push(format!("{}: blob failed verification: {e}", job.label)),
        }
        tel.finish_item(ItemState::Done, &job.label, None);
    }
    if !problems.is_empty() {
        return Err(PipelineError::Gate(format!("Restore blocked, nothing was changed:\n{}", problems.join("\n"))));
    }
    if plan.jobs.is_empty() && plan.skipped.is_empty() && m.registry.is_empty() {
        warnings.push("this backup holds no files to restore".into());
    }
    Ok(plan)
}

// ---- Track A -------------------------------------------------------------------------------

fn track_a_files(
    plan: &FilePlan,
    opts: &PipelineOptions,
    deps: &Deps<'_>,
    cancel: &AtomicBool,
    tel: &mut Tel<'_>,
    report: &mut PipelineReport,
) -> Result<(), PipelineError> {
    let total = plan.jobs.len() + plan.skipped.len();
    let bytes_total: u64 = plan.jobs.iter().map(|j| j.original_bytes).sum();
    tel.begin(Track::A, Stage::Files, total, bytes_total);
    if !opts.dry_run {
        for job in &plan.jobs {
            tel.event(ItemState::Planned, Some(&job.label), Some(&job.nominal), None);
        }
    }

    for s in &plan.skipped {
        tel.finish_item(ItemState::Skipped, &s.label, Some(&s.detail));
        report.files.push(s.clone());
    }
    for job in &plan.jobs {
        check_cancel(cancel)?;
        tel.event(ItemState::Started, Some(&job.label), Some(&job.nominal), None);
        let kept_if_no_overwrite = if opts.overwrite_existing { 0 } else { job.existing };
        let note = job.note.clone().unwrap_or_default();

        if opts.dry_run {
            let detail = format!("{} existing file(s) would be {}. {note}", job.existing, if opts.overwrite_existing { "overwritten" } else { "kept" });
            tel.finish_item(ItemState::Planned, &job.label, Some(&detail));
            report.files.push(FileOutcome {
                label: job.label.clone(),
                target: job.nominal.clone(),
                status: Status::Planned,
                files_written: job.file_count - job.filtered - kept_if_no_overwrite,
                files_kept: kept_if_no_overwrite,
                files_filtered: job.filtered,
                detail: detail.trim().to_string(),
                skipped: job.skipped.clone(),
            });
            continue;
        }

        let blob_paths = compressor::part_paths(&plan.blob_dir, &job.blob_file, &job.parts);
        let extracted = {
            let filter = entry_filter(job);
            compressor::extract_blob_filtered(&blob_paths, &job.target, opts.overwrite_existing, &filter, cancel, &mut |n| tel.add_bytes(n))
        };
        let mut outcome = FileOutcome {
            label: job.label.clone(),
            target: job.nominal.clone(),
            status: Status::Done,
            files_written: 0,
            files_kept: 0,
            files_filtered: 0,
            detail: note,
            skipped: Vec::new(),
        };
        match extracted {
            Ok((s, skipped)) => {
                outcome.files_written = s.files - s.kept - s.filtered;
                outcome.files_kept = s.kept;
                outcome.files_filtered = s.filtered;
                outcome.skipped = skipped;
                if let Some(home) = &job.home {
                    if let Err(e) = deps.fs.adopt(home, &job.target) {
                        outcome.status = Status::Failed;
                        outcome.detail = format!("restored, but the files could not be given to the user: {e}");
                    }
                }
                if let Some(ssh) = &job.ssh_dir {
                    if let Err(e) = deps.fs.secure_ssh(ssh) {
                        outcome.status = Status::Failed;
                        outcome.detail = format!("restored, but ~/.ssh permissions could not be tightened: {e}");
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Err(PipelineError::Cancelled),
            Err(e) => {
                outcome.status = Status::Failed;
                outcome.detail = format!("{e}. If the app is running, close it and run the restore again.");
            }
        }
        let state = if outcome.status == Status::Failed { ItemState::Failed } else { ItemState::Done };
        tel.finish_item(state, &job.label, (!outcome.detail.is_empty()).then_some(outcome.detail.as_str()));
        report.files.push(outcome);
    }
    Ok(())
}

fn track_a_registry(
    entries: &[RegistryEntry],
    from: Os,
    opts: &PipelineOptions,
    deps: &Deps<'_>,
    cancel: &AtomicBool,
    tel: &mut Tel<'_>,
    report: &mut PipelineReport,
) -> Result<(), PipelineError> {
    if entries.is_empty() {
        return Ok(());
    }
    tel.begin(Track::A, Stage::Registry, entries.len(), 0);
    let same_windows = from == Os::Windows && opts.target.os == Os::Windows;
    for entry in entries {
        check_cancel(cancel)?;
        tel.event(ItemState::Started, Some(&entry.key), None, None);
        let (status, detail) = if !same_windows {
            (Status::Skipped, "the Windows Registry is only restored when a Windows backup is restored onto Windows".to_string())
        } else if opts.sandbox_root.is_some() {
            (Status::Skipped, "a sandbox restore never touches the registry".to_string())
        } else {
            match registry::normalize_key(&entry.key) {
                Err(why) => (Status::Skipped, why),
                Ok(subkey) => match entry.values.iter().try_for_each(registry::validate_value) {
                    Err(why) => (Status::Failed, why),
                    Ok(()) if opts.dry_run => (Status::Planned, format!("{} value(s) would be written", entry.values.len())),
                    Ok(()) => match entry.values.iter().try_for_each(|v| deps.registry.set_value(&subkey, v)) {
                        Ok(()) => (Status::Done, format!("{} value(s) written", entry.values.len())),
                        Err(e) => (Status::Failed, e),
                    },
                },
            }
        };
        let state = match status {
            Status::Done => ItemState::Done,
            Status::Planned => ItemState::Planned,
            Status::Skipped => ItemState::Skipped,
            Status::Failed => ItemState::Failed,
        };
        tel.finish_item(state, &entry.key, Some(&detail));
        report.registry.push(Outcome { label: entry.key.clone(), status, detail, attempts: 0 });
    }
    Ok(())
}

fn track_a_boot(
    opts: &PipelineOptions,
    deps: &Deps<'_>,
    cancel: &AtomicBool,
    tel: &mut Tel<'_>,
    report: &mut PipelineReport,
) -> Result<(), PipelineError> {
    if !boot_snapshot::boot_guard_dir(&opts.bundle_dir).join(SNAPSHOT_FILE).is_file() {
        return Ok(());
    }
    tel.begin(Track::A, Stage::BootGuard, 1, 0);
    let label = "dual-boot recovery";
    tel.event(ItemState::Started, Some(label), None, None);
    let outcome = match (deps.boot, &opts.sandbox_root) {
        (_, Some(_)) => BootOutcome::Skipped("a sandbox restore never touches the EFI System Partition".into()),
        (None, _) => BootOutcome::Skipped("no boot support for this operating system yet; the snapshot stays in the bundle".into()),
        (Some(ops), None) => {
            let ro = RecoverOptions { dry_run: opts.dry_run, fstab_path: opts.fstab_path.clone() };
            match recover::recover(ops, &opts.bundle_dir, &ro, cancel) {
                Ok(r) => BootOutcome::Recovered(r),
                Err(e) if e == CANCELLED => return Err(PipelineError::Cancelled),
                Err(e) => BootOutcome::Failed(e),
            }
        }
    };
    let (state, detail) = match &outcome {
        BootOutcome::Recovered(r) => (if r.dry_run { ItemState::Planned } else { ItemState::Done }, format!("{} warning(s)", r.warnings.len())),
        BootOutcome::Skipped(why) => (ItemState::Skipped, why.clone()),
        BootOutcome::Failed(why) => (ItemState::Failed, why.clone()),
        BootOutcome::NotInBundle => (ItemState::Skipped, String::new()),
    };
    if let BootOutcome::Recovered(r) = &outcome {
        if r.uuid.changed {
            tel.rescue = Some(RescueInfo { old_uuid: r.uuid.old.clone(), new_uuid: r.uuid.new.clone(), script_path: r.uuid.rescue_script.clone() });
        }
    }
    tel.finish_item(state, label, Some(&detail));
    report.boot = outcome;
    Ok(())
}

// ---- Track B planning ------------------------------------------------------------------------

struct PkgJob {
    name: String,
    pm: Pm,
    id: String,
    vscode: bool,
    /// Windows to Windows: the whole fallback chain (winget, scoop, chocolatey, direct download).
    spec: Option<InstallSpec>,
}

fn pkg_label(name: &str, pm: Pm, id: &str) -> String {
    format!("{name} ({pm:?} {id})")
}

fn job_label(job: &PkgJob) -> String {
    match &job.spec {
        Some(spec) if spec.steps().is_empty() => format!("{} (Direct download)", job.name),
        _ => pkg_label(&job.name, job.pm, &job.id),
    }
}

/// Everything that needs a person: failed or skipped packages, with the reason that was recorded.
fn manual_items(packages: &[Outcome]) -> Vec<ManualItem> {
    packages
        .iter()
        .filter(|o| matches!(o.status, Status::Failed | Status::Skipped))
        .map(|o| {
            let (name, hint) = match o.label.split_once(" (") {
                Some((n, rest)) => (n.to_string(), rest.trim_end_matches(')').to_string()),
                None => (o.label.clone(), String::new()),
            };
            ManualItem { name, reason: o.detail.clone(), hint }
        })
        .collect()
}

fn skipped_outcome(label: String, detail: String) -> Outcome {
    Outcome { label, status: Status::Skipped, detail, attempts: 0 }
}

/// Packages to install on this machine, plus everything that has no installable equivalent
/// (reported, never silently dropped).
fn plan_packages(m: &BackupManifest, from: Os, opts: &PipelineOptions, warnings: &mut Vec<String>) -> (Vec<PkgJob>, Vec<Outcome>) {
    let (mut jobs, mut skipped): (Vec<PkgJob>, Vec<Outcome>) = (Vec::new(), Vec::new());
    // One entry per id, however many profile paths the app had.
    let mut apps: Vec<(String, Vec<String>, InstallSpec)> = Vec::new();
    let mut natives: Vec<(String, Pm, String)> = Vec::new();
    for app in &m.apps {
        if let Some((pm, id)) = app.native_package() {
            if !natives.iter().any(|(_, p, i)| *p == pm && i == id) {
                natives.push((app.name.clone(), pm, id.to_string()));
            }
            continue;
        }
        if app.is_portable() {
            let label = format!("{} (portable)", app.name);
            if !skipped.iter().any(|o| o.label == label) {
                let same_os = from == opts.target.os;
                skipped.push(Outcome {
                    label,
                    status: if same_os { Status::Done } else { Status::Skipped },
                    detail: if same_os {
                        "portable app: its folder came back with the files, nothing to install".into()
                    } else {
                        "portable Windows app: it does not run on this system".into()
                    },
                    attempts: 0,
                });
            }
            continue;
        }
        let spec = app.spec();
        if !spec.has_any() {
            if !skipped.iter().any(|o| o.label == app.name) {
                skipped.push(skipped_outcome(app.name.clone(), "no package id was recorded; install it manually".into()));
            }
            continue;
        }
        let key = spec.display_id(&app.name);
        match apps.iter_mut().find(|(i, _, _)| i.eq_ignore_ascii_case(&key)) {
            Some((_, names, _)) if !names.contains(&app.name) => names.push(app.name.clone()),
            Some(_) => {}
            None => apps.push((key, vec![app.name.clone()], spec)),
        }
    }
    plan_native_packages(natives, from, &opts.target, &mut jobs, &mut skipped);
    if apps.is_empty() {
        return (jobs, skipped);
    }

    let env = &opts.target;
    let map = (from == Os::Windows && env.os == Os::Linux).then(|| {
        let (map, w) = PackageMap::load(&opts.bundle_dir);
        warnings.extend(w);
        map
    });
    for (id, names, spec) in apps {
        let name = names.join(", ");
        let vscode = id.eq_ignore_ascii_case(VSCODE_WINGET_ID);
        match (from, env.os) {
            (Os::Windows, Os::Windows) => {
                let steps = spec.steps();
                if steps.is_empty() && spec.direct.is_none() {
                    skipped.push(skipped_outcome(pkg_label(&name, Pm::Winget, &id), "not a valid package id".into()));
                } else {
                    let (pm, jid) = steps.first().cloned().unwrap_or((Pm::Winget, id.clone()));
                    jobs.push(PkgJob { name, pm, id: jid, vscode, spec: Some(spec) });
                }
            }
            (Os::Windows, Os::Linux) => {
                // Scoop and Chocolatey packages only exist on Windows; only a winget id can be translated.
                let Some(id) = spec.winget.clone() else {
                    skipped.push(skipped_outcome(name, "only a Windows package manager knew this app; install it manually".into()));
                    continue;
                };
                let Some(native) = env.linux_pm else {
                    skipped.push(skipped_outcome(pkg_label(&name, Pm::Winget, &id), "this distribution's package manager could not be detected".into()));
                    continue;
                };
                let mapping = map.as_ref().expect("loaded for Windows to Linux").translate(Pm::Winget, &id, Target::Linux { native, flatpak: env.flatpak });
                match (mapping.class, mapping.install) {
                    (Class::ExactMatch, Some(install)) => {
                        if !jobs.iter().any(|j| j.pm == install.pm && j.id == install.id) {
                            jobs.push(PkgJob { name, pm: install.pm, id: install.id, vscode, spec: None });
                        }
                    }
                    _ => {
                        let alternatives: Vec<String> = mapping.alternatives.iter().map(|a| format!("{:?}: {}", a.kind, a.target)).collect();
                        let mut detail = mapping.note.unwrap_or_else(|| "no package for this system".into());
                        if !alternatives.is_empty() {
                            detail.push_str(&format!(" Alternatives: {}.", alternatives.join("; ")));
                        }
                        skipped.push(skipped_outcome(pkg_label(&name, Pm::Winget, &id), detail));
                    }
                }
            }
            _ => skipped.push(skipped_outcome(
                pkg_label(&name, Pm::Winget, &id),
                "package ids of this backup do not say which package manager they belong to; install it manually".into(),
            )),
        }
    }
    (jobs, skipped)
}

/// Is this package manager usable on the machine being restored onto?
fn manager_available(env: &TargetEnv, pm: Pm) -> bool {
    match pm {
        Pm::Apt => env.linux_pm == Some(LinuxPm::Apt),
        Pm::Dnf => env.linux_pm == Some(LinuxPm::Dnf),
        Pm::Pacman => env.linux_pm == Some(LinuxPm::Pacman),
        Pm::Flatpak => env.flatpak,
        Pm::Snap => env.snap,
        Pm::Winget | Pm::Scoop | Pm::Choco => false,
    }
}

/// Linux packages (apt, pacman, flatpak, snap) come back through their own manager. A manager the
/// new system does not have, or a Windows target, sends the app to the manual list: never dropped.
fn plan_native_packages(natives: Vec<(String, Pm, String)>, from: Os, env: &TargetEnv, jobs: &mut Vec<PkgJob>, skipped: &mut Vec<Outcome>) {
    for (name, pm, id) in natives {
        let label = pkg_label(&name, pm, &id);
        if from != Os::Linux || env.os != Os::Linux {
            skipped.push(skipped_outcome(label, "a Linux package has no installable equivalent on this system; install it manually".into()));
        } else if !manager_available(env, pm) {
            skipped.push(skipped_outcome(label, format!("{pm:?} is not available on this system; install {name} manually or install {pm:?} first")));
        } else if !crate::migrate::packages::id_ok(pm, &id) {
            skipped.push(skipped_outcome(label, "not a valid package id".into()));
        } else if !jobs.iter().any(|j| j.pm == pm && j.id == id) {
            jobs.push(PkgJob { name, pm, id, vscode: false, spec: None });
        }
    }
}

struct ExtensionPlan {
    ids: Vec<String>,
    skipped: Vec<Outcome>,
}

/// VS Code extension ids: the manifest list, or `extensions.json` read out of the bundled
/// `.vscode\extensions` blob. Extension folders themselves are never copied across systems.
fn plan_extensions(dir: &Path, m: &BackupManifest, warnings: &mut Vec<String>) -> ExtensionPlan {
    let mut raw: Vec<String> = m.vscode_extensions.clone();
    if raw.is_empty() {
        let wanted = |t: &str| t.replace('\\', "/").to_ascii_lowercase().ends_with("/.vscode/extensions");
        for app in m.apps.iter().filter(|a| a.config_path.as_deref().is_some_and(wanted)) {
            let Some(blob) = &app.blob_file else { continue };
            let blob_paths = compressor::part_paths(&bundle::blob_root(dir), blob, &app.stats.blob_parts);
            match compressor::read_entry(&blob_paths, "extensions.json", MAX_EXTENSIONS_JSON) {
                Ok(Some(bytes)) => match crate::migrate::extensions::parse_extensions_json(&String::from_utf8_lossy(&bytes)) {
                    Ok(ids) => raw.extend(ids),
                    Err(e) => warnings.push(format!("{}: {e}", app.name)),
                },
                Ok(None) => {}
                Err(e) => warnings.push(format!("{}: extensions.json could not be read: {e}", app.name)),
            }
        }
    }
    let (mut ids, mut skipped): (Vec<String>, Vec<Outcome>) = (Vec::new(), Vec::new());
    for id in raw {
        if !valid_extension_id(&id) {
            skipped.push(skipped_outcome(id, "not a valid extension id".into()));
        } else if !ids.iter().any(|x| x.eq_ignore_ascii_case(&id)) {
            ids.push(id);
        }
    }
    ExtensionPlan { ids, skipped }
}

// ---- Track B ---------------------------------------------------------------------------------

/// Probes every `poll_interval` for as long as it takes. Offline is a normal state, never an error;
/// only cancellation ends the wait without a connection.
fn wait_for_network(
    opts: &PipelineOptions,
    deps: &Deps<'_>,
    cancel: &AtomicBool,
    tel: &mut Tel<'_>,
    known_offline: bool,
) -> Result<(), PipelineError> {
    // `known_offline`: the caller's own probe just failed, so pause before the next one.
    let (mut waited, mut skip_probe) = (known_offline, known_offline);
    loop {
        check_cancel(cancel)?;
        if !skip_probe && deps.net.online() {
            if waited {
                tel.event(ItemState::Done, Some("network"), Some("online"), None);
            }
            return Ok(());
        }
        (waited, skip_probe) = (true, false);
        tel.event(ItemState::Waiting, Some("network"), Some(&format!("offline; checking again in {}s", opts.poll_interval.as_secs())), None);
        deps.clock.sleep(opts.poll_interval, cancel);
    }
}

/// One probe; if the network is down, waits (probing every `poll_interval`) until it is back.
fn ensure_online(opts: &PipelineOptions, deps: &Deps<'_>, cancel: &AtomicBool, tel: &mut Tel<'_>) -> Result<(), PipelineError> {
    if deps.net.online() { Ok(()) } else { wait_for_network(opts, deps, cancel, tel, true) }
}

fn install_state(s: InstallStatus) -> (Status, ItemState) {
    match s {
        InstallStatus::Installed | InstallStatus::AlreadyInstalled | InstallStatus::RebootRequired | InstallStatus::Portable => (Status::Done, ItemState::Done),
        InstallStatus::Planned => (Status::Planned, ItemState::Planned),
        InstallStatus::Skipped => (Status::Skipped, ItemState::Skipped),
        InstallStatus::NotFound | InstallStatus::Failed => (Status::Failed, ItemState::Failed),
    }
}

/// Retries a failed install (singly, so one bad package cannot take a batch down with it) up to
/// `max_attempts` times, waiting for the network before every attempt. The user can end the retries
/// (`Controls::skip`) or cut the pause short for one more attempt (`Controls::retry_now`).
fn settle(
    label: &str,
    first: (InstallStatus, String),
    mut again: impl FnMut() -> (InstallStatus, String),
    opts: &PipelineOptions,
    deps: &Deps<'_>,
    cancel: &AtomicBool,
    tel: &mut Tel<'_>,
) -> Result<(Outcome, bool), PipelineError> {
    let (mut result, mut attempts) = (first, 1u32);
    let mut bonus = 0u32;
    while result.0 == InstallStatus::Failed {
        if deps.controls.is_skipped(label) {
            let detail = format!("skipped by you after {attempts} attempt(s): {}", result.1);
            tel.finish_item(ItemState::Skipped, label, Some(&detail));
            return Ok((Outcome { label: label.to_string(), status: Status::Skipped, detail, attempts }, false));
        }
        let forced = deps.controls.take_retry(label);
        if attempts >= opts.max_attempts + bonus && !forced {
            break;
        }
        if forced {
            bonus += 1;
        }
        tel.event(ItemState::Retrying, Some(label), Some(&result.1), Some((attempts + 1, opts.max_attempts + bonus)));
        if !forced {
            deps.clock.sleep(opts.retry_backoff * attempts, cancel);
            check_cancel(cancel)?;
            // The user may have pressed Skip or Retry during the pause.
            if deps.controls.is_skipped(label) {
                continue;
            }
            if deps.controls.take_retry(label) {
                bonus += 1;
            }
        }
        ensure_online(opts, deps, cancel, tel)?;
        result = again();
        attempts += 1;
    }
    let (status, state) = install_state(result.0);
    let detail = if result.0 == InstallStatus::RebootRequired { format!("a reboot is required. {}", result.1) } else { result.1 };
    tel.finish_item(state, label, Some(&detail));
    Ok((Outcome { label: label.to_string(), status, detail, attempts }, status == Status::Done))
}

fn track_b(
    jobs: &[PkgJob],
    extensions: &ExtensionPlan,
    opts: &PipelineOptions,
    deps: &Deps<'_>,
    cancel: &AtomicBool,
    tel: &mut Tel<'_>,
    report: &mut PipelineReport,
) -> Result<(), PipelineError> {
    report.extensions.extend(extensions.skipped.iter().cloned());
    let total = jobs.len() + extensions.ids.len();
    if total == 0 {
        return Ok(()); // nothing needs the network: do not wait for it
    }

    if opts.dry_run {
        tel.begin(Track::B, Stage::Packages, total, 0);
        for job in jobs {
            let label = job_label(job);
            tel.finish_item(ItemState::Planned, &label, None);
            report.packages.push(Outcome { label, status: Status::Planned, detail: "would be installed once the network is up".into(), attempts: 0 });
        }
        for id in &extensions.ids {
            tel.finish_item(ItemState::Planned, id, None);
            report.extensions.push(Outcome { label: id.clone(), status: Status::Planned, detail: "would be installed through VS Code".into(), attempts: 0 });
        }
        return Ok(());
    }

    tel.begin(Track::B, Stage::WaitNetwork, total, 0);
    // The whole to-do list is announced first, so a UI can show it (and offer Skip) while offline.
    for job in jobs {
        tel.stage = Stage::Packages;
        tel.event(ItemState::Planned, Some(&job_label(job)), None, None);
    }
    for id in &extensions.ids {
        tel.stage = Stage::Extensions;
        tel.event(ItemState::Planned, Some(id), None, None);
    }
    tel.stage = Stage::WaitNetwork;
    tel.event(ItemState::Started, Some("network"), Some("waiting for connectivity before installing"), None);
    wait_for_network(opts, deps, cancel, tel, false)?;

    tel.begin(Track::B, Stage::Packages, total, 0);
    let mut vscode_ok: Option<bool> = None;

    // Windows to Windows: each app runs its own chain, winget first, then scoop, chocolatey and a
    // recorded direct download. A package that exists nowhere is "not found" at once (no retries);
    // a real failure retries the whole chain.
    for job in jobs.iter().filter(|j| j.spec.is_some()) {
        check_cancel(cancel)?;
        let label = job_label(job);
        if deps.controls.is_skipped(&label) {
            tel.finish_item(ItemState::Skipped, &label, Some("skipped by you"));
            report.packages.push(skipped_outcome(label, "skipped by you".into()));
            continue;
        }
        ensure_online(opts, deps, cancel, tel)?;
        tel.event(ItemState::Started, Some(&label), None, None);
        let spec = job.spec.as_ref().expect("filtered on spec");
        let steps = spec.steps();
        let first = match steps.first() {
            Some((pm, id)) => deps.installer.install_batch(*pm, std::slice::from_ref(id)).pop().unwrap_or((InstallStatus::Failed, "the installer returned no result".into())),
            None => (InstallStatus::NotFound, String::new()),
        };
        let chained = pkgsource::continue_chain(deps.installer, spec, steps.len().min(1), first);
        let (outcome, ok) = settle(
            &label,
            (chained.status, chained.detail),
            || {
                let c = pkgsource::run_chain(deps.installer, spec);
                (c.status, c.detail)
            },
            opts,
            deps,
            cancel,
            tel,
        )?;
        if job.vscode {
            vscode_ok = Some(ok);
        }
        report.packages.push(outcome);
    }

    let mut pms: Vec<Pm> = Vec::new();
    for j in jobs.iter().filter(|j| j.spec.is_none()) {
        if !pms.contains(&j.pm) {
            pms.push(j.pm);
        }
    }
    for pm in pms {
        let group: Vec<&PkgJob> = jobs.iter().filter(|j| j.spec.is_none() && j.pm == pm).collect();
        for batch in group.chunks(deps.installer.max_batch(pm).max(1)) {
            check_cancel(cancel)?;
            // Items the user skipped while they were waiting are reported, not installed.
            let mut live: Vec<&PkgJob> = Vec::new();
            for job in batch {
                let label = job_label(job);
                if deps.controls.is_skipped(&label) {
                    tel.finish_item(ItemState::Skipped, &label, Some("skipped by you"));
                    report.packages.push(skipped_outcome(label, "skipped by you".into()));
                } else {
                    live.push(job);
                }
            }
            if live.is_empty() {
                continue;
            }
            ensure_online(opts, deps, cancel, tel)?;
            let names = live.iter().map(|j| pkg_label(&j.name, j.pm, &j.id)).collect::<Vec<_>>().join(", ");
            tel.event(ItemState::Started, Some(&names), None, None);
            let ids: Vec<String> = live.iter().map(|j| j.id.clone()).collect();
            let mut results = deps.installer.install_batch(pm, &ids).into_iter();
            for job in live {
                let first = results.next().unwrap_or((InstallStatus::Failed, "the installer returned no result".into()));
                let label = job_label(job);
                let single = [job.id.clone()];
                let (outcome, ok) = settle(
                    &label,
                    first,
                    || deps.installer.install_batch(job.pm, &single).pop().unwrap_or((InstallStatus::Failed, "the installer returned no result".into())),
                    opts,
                    deps,
                    cancel,
                    tel,
                )?;
                if job.vscode {
                    vscode_ok = Some(ok);
                }
                report.packages.push(outcome);
            }
        }
    }

    if extensions.ids.is_empty() {
        return Ok(());
    }
    tel.stage = Stage::Extensions;
    for id in &extensions.ids {
        check_cancel(cancel)?;
        if deps.controls.is_skipped(id) {
            tel.finish_item(ItemState::Skipped, id, Some("skipped by you"));
            report.extensions.push(skipped_outcome(id.clone(), "skipped by you".into()));
            continue;
        }
        if vscode_ok == Some(false) {
            tel.finish_item(ItemState::Skipped, id, Some("VS Code was not installed"));
            report.extensions.push(skipped_outcome(id.clone(), "VS Code was not installed, so its extensions were not installed".into()));
            continue;
        }
        ensure_online(opts, deps, cancel, tel)?;
        tel.event(ItemState::Started, Some(id), None, None);
        let first = deps.extensions.install(id);
        let (outcome, _) = settle(id, first, || deps.extensions.install(id), opts, deps, cancel, tel)?;
        report.extensions.push(outcome);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
