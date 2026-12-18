//! Command line of the headless restore (`PRE --auto-restore ...`), run by the Windows first-logon
//! command and the Linux first-boot service (see `unattend/`).
//!
//! ```text
//! PRE --auto-restore [--bundle <dir>] [--target-user <name>] [--dry-run] [--headless | --window]
//! ```
//! * `--bundle <dir>`: a `\PRE_RECOVERY\` folder (or a legacy `PostFormatBackup` folder, or its
//!   `manifest.json`). Without it the bundle is looked up next to the running executable.
//! * `--target-user <name>`: whose home gets the files. Required on Linux (the service runs as
//!   root); on Windows it can only be the signed-in user.
//! * `--dry-run`: verify everything and report, change nothing, do not wait for the network.
//! * `--headless` / `--window`: with `--auto-restore`, Windows opens the window on the restore step
//!   (live telemetry) unless `--headless`; Linux stays headless (the root service has no desktop)
//!   unless `--window`.
//!
//! Without `--auto-restore` the program starts the window as before; the other flags are then an error
//! rather than silently ignored. The parsing and discovery logic is pure and tested; [`run`] wires
//! the real machine bindings and is never run by tests.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::boot_guard::BootOps;
use crate::host::{self, CodeCli, LinuxInstaller, SystemClock, TcpProbe, UnixFs};
use crate::migrate::paths::Os;
use crate::pipeline::{self, Controls, Deps, NoopFs, PipelineError, PipelineOptions, TargetEnv, TelemetryEvent};
use crate::recovery::bundle::{self, BUNDLE_DIR_NAME};
use crate::registry::WinRegistry;
use crate::restore::{self, Winget};

pub const USAGE: &str = "usage: PRE --auto-restore [--bundle <dir>] [--target-user <name>] [--dry-run] [--install-scoop] [--headless | --window]";

pub const EXIT_OK: i32 = 0;
/// The restore finished but some items failed (see the report).
pub const EXIT_PARTIAL: i32 = 1;
/// Bad command line or unusable bundle.
pub const EXIT_USAGE: i32 = 2;
/// Integrity gate or pre-write verification failed: nothing was written or installed.
pub const EXIT_ABORTED: i32 = 3;
pub const EXIT_CANCELLED: i32 = 130;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CliArgs {
    pub dry_run: bool,
    pub headless: bool,
    pub window: bool,
    /// Let the fallback chain install Scoop when it is missing (ADL-0015).
    pub install_scoop: bool,
    pub bundle: Option<PathBuf>,
    pub target_user: Option<String>,
}

/// `Ok(None)`: not a headless invocation, start the window.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Option<CliArgs>, String> {
    let mut auto = false;
    let mut out = CliArgs::default();
    let (mut seen_bundle, mut seen_user) = (false, false);
    let mut stray: Vec<OsString> = Vec::new();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let text = arg.to_str().map(str::to_string);
        let (flag, inline) = match &text {
            Some(t) => match t.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
                _ => (t.clone(), None),
            },
            None => {
                stray.push(arg);
                continue;
            }
        };
        match flag.as_str() {
            "--auto-restore" => {
                if auto {
                    return Err("--auto-restore was given twice".into());
                }
                auto = true;
            }
            "--dry-run" => {
                if out.dry_run {
                    return Err("--dry-run was given twice".into());
                }
                out.dry_run = true;
            }
            "--install-scoop" => {
                if std::mem::replace(&mut out.install_scoop, true) {
                    return Err("--install-scoop was given twice".into());
                }
            }
            "--headless" | "--window" => {
                let slot = if flag == "--headless" { &mut out.headless } else { &mut out.window };
                if std::mem::replace(slot, true) {
                    return Err(format!("{flag} was given twice"));
                }
            }
            "--bundle" | "--target-user" => {
                let value = match inline {
                    Some(v) => v,
                    None => match it.next() {
                        Some(v) => v.into_string().map_err(|_| format!("{flag} needs a text value"))?,
                        None => return Err(format!("{flag} needs a value")),
                    },
                };
                if value.is_empty() || value.starts_with("--") {
                    return Err(format!("{flag} needs a value"));
                }
                if flag == "--bundle" {
                    if std::mem::replace(&mut seen_bundle, true) {
                        return Err("--bundle was given twice".into());
                    }
                    out.bundle = Some(PathBuf::from(value));
                } else {
                    if std::mem::replace(&mut seen_user, true) {
                        return Err("--target-user was given twice".into());
                    }
                    if !valid_user_name(&value) {
                        return Err(format!("{value:?} is not a valid user name"));
                    }
                    out.target_user = Some(value);
                }
            }
            _ => stray.push(arg),
        }
    }
    if !auto {
        // Window mode. The flags below only make sense for a headless run.
        if out.dry_run || out.install_scoop || seen_bundle || seen_user || out.headless || out.window {
            return Err("--dry-run, --install-scoop, --bundle, --target-user, --headless and --window need --auto-restore".into());
        }
        return Ok(None);
    }
    if out.headless && out.window {
        return Err("--headless and --window exclude each other".into());
    }
    if let Some(extra) = stray.first() {
        return Err(format!("unexpected argument {:?}", extra));
    }
    Ok(Some(out))
}

/// Letters, digits, `_`, `-` and `.`; never starts with `-`; at most 64 characters. Safe as a
/// command-line argument and as a folder name.
pub fn valid_user_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with(['-', '.'])
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Finds the bundle for `--auto-restore` without `--bundle`: next to the executable
/// (`X:\PRE_RECOVERY\PRE.exe` sits beside its `manifest.json`), in a `PRE_RECOVERY` folder beside it,
/// or in a legacy `PostFormatBackup\<stamp>` folder (newest wins).
pub fn discover_bundle(exe_dir: &Path) -> Result<PathBuf, String> {
    if bundle::manifest_path(exe_dir).is_some() {
        return Ok(exe_dir.to_path_buf());
    }
    let beside = exe_dir.join(BUNDLE_DIR_NAME);
    if bundle::manifest_path(&beside).is_some() {
        return Ok(beside);
    }
    let legacy = exe_dir.join(crate::backup::LEGACY_DIR_NAME);
    let is_legacy_folder = exe_dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case(crate::backup::LEGACY_DIR_NAME));
    for candidate in [legacy.as_path(), if is_legacy_folder { exe_dir } else { Path::new("") }] {
        if !candidate.as_os_str().is_empty() {
            if let Some(found) = restore::resolve_backup_path(candidate) {
                return Ok(found);
            }
        }
    }
    Err(format!(
        "no backup found next to {}: looked for manifest.json here, in {BUNDLE_DIR_NAME}\\ and in {}\\<timestamp>\\ (use --bundle <dir>)",
        exe_dir.display(),
        crate::backup::LEGACY_DIR_NAME
    ))
}

/// A validated invocation: where the bundle is and who it is restored for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    pub bundle_dir: PathBuf,
    pub dry_run: bool,
    pub target_user: Option<String>,
}

pub fn plan_invocation(args: &CliArgs, exe_dir: &Path, target_os: Os, current_user: Option<&str>) -> Result<Invocation, String> {
    let bundle_dir = match &args.bundle {
        Some(given) => restore::resolve_backup_path(given)
            .ok_or_else(|| format!("{} is not a backup folder (no manifest.json or backup_manifest.json)", given.display()))?,
        None => discover_bundle(exe_dir)?,
    };
    match (target_os, &args.target_user) {
        (Os::Linux, None) => return Err("--target-user <name> is required on Linux (the restore runs as root and must know whose home to fill)".into()),
        (Os::Windows, Some(user)) if !current_user.is_some_and(|c| c.eq_ignore_ascii_case(user)) => {
            return Err(format!("--target-user {user} is not the signed-in user; sign in as that user and run PRE again"));
        }
        _ => {}
    }
    Ok(Invocation { bundle_dir, dry_run: args.dry_run, target_user: args.target_user.clone() })
}

// ---- The real run (never executed by tests) -------------------------------------------------------

struct Log {
    file: Option<std::fs::File>,
}

impl Log {
    fn open() -> Self {
        let dir = if cfg!(windows) { std::env::temp_dir() } else { PathBuf::from("/var/log") };
        let file = [dir.join("pre-auto-restore.log"), std::env::temp_dir().join("pre-auto-restore.log")]
            .iter()
            .find_map(|p| OpenOptions::new().create(true).append(true).open(p).ok());
        Log { file }
    }

    /// Release builds have no console on Windows, so every line also goes to the log file.
    fn line(&mut self, text: &str) {
        println!("{text}");
        if let Some(f) = &mut self.file {
            let _ = writeln!(f, "{text}");
        }
    }
}

pub(crate) fn target_env(os: Os, user: Option<&str>) -> Result<TargetEnv, String> {
    if os == Os::Windows {
        return Ok(TargetEnv::windows());
    }
    let user = user.ok_or("--target-user is required")?;
    let passwd = std::fs::read_to_string("/etc/passwd").map_err(|e| format!("cannot read /etc/passwd: {e}"))?;
    let home = host::home_from_passwd(&passwd, user)?;
    let os_release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let flatpak = restore::hidden_command("flatpak").arg("--version").output().is_ok_and(|o| o.status.success());
    let snap = restore::hidden_command("snap").arg("--version").output().is_ok_and(|o| o.status.success());
    Ok(TargetEnv { os, linux_home: Some(home), linux_pm: host::detect_linux_pm(&os_release), flatpak, snap })
}

/// The operating system this build runs on.
pub fn this_os() -> Os {
    if cfg!(windows) { Os::Windows } else { Os::Linux }
}

/// Whether `--auto-restore` should open the window (live telemetry) instead of running headless.
pub fn wants_window(args: &CliArgs, os: Os) -> bool {
    !args.headless && (os == Os::Windows || args.window)
}

/// Bundle, user and target machine for `args`, resolved against the real environment.
pub fn resolve(args: &CliArgs) -> Result<(Invocation, TargetEnv), String> {
    let os = this_os();
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
    let current_user = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).ok();
    let inv = plan_invocation(args, &exe_dir, os, current_user.as_deref())?;
    let env = target_env(os, inv.target_user.as_deref())?;
    Ok((inv, env))
}

pub fn pipeline_options(inv: &Invocation, env: TargetEnv) -> PipelineOptions {
    let os = env.os;
    let mut opts = PipelineOptions::new(inv.bundle_dir.clone(), env);
    opts.dry_run = inv.dry_run;
    if os == Os::Linux && Path::new("/etc/fstab").is_file() {
        opts.fstab_path = Some(PathBuf::from("/etc/fstab"));
    }
    opts
}

/// Builds the real machine bindings for `env` and hands them to `f`. Never called by tests.
pub fn with_real_deps<R>(env: &TargetEnv, user: Option<&str>, controls: &Controls, f: impl FnOnce(&Deps<'_>) -> R) -> R {
    let clock = SystemClock::new();
    let net = TcpProbe;
    let ext = CodeCli;
    let registry = WinRegistry;
    let (winget, linux_installer) = (Winget, LinuxInstaller::new(env.linux_pm));
    let installer: &dyn restore::Installer = if env.os == Os::Windows { &winget } else { &linux_installer };
    let unix_fs = UnixFs::new(user.unwrap_or_default());
    let fs: &dyn pipeline::TargetFs = if env.os == Os::Windows { &NoopFs } else { &unix_fs };
    #[cfg(windows)]
    let windows_boot = crate::boot_guard::windows::WindowsBootOps::new();
    #[cfg(windows)]
    let boot: Option<&dyn BootOps> = Some(&windows_boot);
    #[cfg(not(windows))]
    let boot: Option<&dyn BootOps> = None;
    let deps = Deps { controls, installer, extensions: &ext, net: &net, clock: &clock, boot, registry: &registry, fs };
    f(&deps)
}

/// Runs the headless restore and returns the process exit code.
pub fn run(args: CliArgs) -> i32 {
    let mut log = Log::open();
    let (inv, env) = match resolve(&args) {
        Ok(v) => v,
        Err(e) => {
            log.line(&format!("PRE: {e}"));
            return EXIT_USAGE;
        }
    };
    let opts = pipeline_options(&inv, env);
    crate::pkgsource::set_bootstrap_scoop(args.install_scoop);
    let cancel = AtomicBool::new(false);
    let controls = Controls::default();
    log.line(&format!("PRE: restoring from {}{}", inv.bundle_dir.display(), if inv.dry_run { " (dry run)" } else { "" }));

    let result = with_real_deps(&opts.target, inv.target_user.as_deref(), &controls, |deps| {
        pipeline::run(&opts, deps, &cancel, &mut |event: TelemetryEvent| {
            if let Ok(json) = serde_json::to_string(&event) {
                log.line(&json);
            }
        })
    });
    match result {
        Ok(report) => {
            if let Ok(json) = serde_json::to_string_pretty(&report) {
                log.line(&json);
            }
            if report.has_failures() { EXIT_PARTIAL } else { EXIT_OK }
        }
        Err(PipelineError::Cancelled) => {
            log.line("PRE: cancelled");
            EXIT_CANCELLED
        }
        Err(e @ PipelineError::Gate(_)) => {
            log.line(&format!("PRE: {e}"));
            EXIT_ABORTED
        }
        Err(e @ PipelineError::Invalid(_)) => {
            log.line(&format!("PRE: {e}"));
            EXIT_USAGE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::manifest::{BUNDLE_MANIFEST_FILE, MANIFEST_FILE};

    fn args(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    fn ok(v: &[&str]) -> CliArgs {
        parse(args(v)).unwrap().expect("headless")
    }

    #[test]
    fn the_contract_flags_all_parse_in_both_spellings() {
        assert_eq!(ok(&["--auto-restore"]), CliArgs::default());
        assert_eq!(
            ok(&["--auto-restore", "--dry-run", "--bundle", r"E:\PRE_RECOVERY", "--target-user", "bob"]),
            CliArgs { dry_run: true, bundle: Some(PathBuf::from(r"E:\PRE_RECOVERY")), target_user: Some("bob".into()), ..Default::default() }
        );
        assert_eq!(ok(&["--bundle=/mnt/usb/PRE_RECOVERY", "--target-user=bob", "--auto-restore"]).bundle, Some(PathBuf::from("/mnt/usb/PRE_RECOVERY")));
        // The exact line the Linux first-boot script runs.
        assert_eq!(
            ok(&["--auto-restore", "--bundle", "/media/bob/USB/PRE_RECOVERY", "--target-user", "bob", "--dry-run"]).target_user.as_deref(),
            Some("bob")
        );
        // A path with spaces and `=` inside the value.
        assert_eq!(ok(&["--auto-restore", "--bundle=/mnt/my usb/a=b"]).bundle, Some(PathBuf::from("/mnt/my usb/a=b")));
    }

    #[test]
    fn without_auto_restore_the_window_starts_as_before() {
        assert_eq!(parse(args(&[])).unwrap(), None);
        assert_eq!(parse(args(&["--restore", r"D:\PostFormatBackup\20261111-154522"])).unwrap(), None);
        assert_eq!(parse(args(&[r"E:\PRE_RECOVERY"])).unwrap(), None);
    }

    #[test]
    fn headless_only_flags_without_auto_restore_are_an_error_not_ignored() {
        for v in [&["--dry-run"][..], &["--bundle", "x"], &["--target-user", "bob"], &["--bundle=x"], &["--headless"], &["--window"]] {
            let err = parse(args(v)).unwrap_err();
            assert!(err.contains("need --auto-restore"), "{v:?}: {err}");
        }
    }

    #[test]
    fn malformed_command_lines_are_rejected_with_a_reason() {
        for (v, why) in [
            (&["--auto-restore", "--bundle"][..], "--bundle needs a value"),
            (&["--auto-restore", "--bundle", "--dry-run"], "--bundle needs a value"),
            (&["--auto-restore", "--target-user"], "--target-user needs a value"),
            (&["--auto-restore", "--bundle="], "--bundle needs a value"),
            (&["--auto-restore", "--auto-restore"], "twice"),
            (&["--auto-restore", "--dry-run", "--dry-run"], "twice"),
            (&["--auto-restore", "--bundle", "a", "--bundle", "b"], "twice"),
            (&["--auto-restore", "--target-user", "a", "--target-user=b"], "twice"),
            (&["--auto-restore", "--frobnicate"], "unexpected argument"),
            (&["--auto-restore", r"E:\PRE_RECOVERY"], "unexpected argument"),
            (&["--auto-restore", "--target-user", "bob; rm -rf /"], "not a valid user name"),
            (&["--auto-restore", "--target-user", "-r"], "not a valid user name"),
            (&["--auto-restore", "--target-user", "../x"], "not a valid user name"),
        ] {
            let err = parse(args(v)).unwrap_err();
            assert!(err.contains(why), "{v:?}: {err}");
        }
    }

    #[test]
    fn window_and_headless_decide_where_auto_restore_shows_up() {
        let plain = ok(&["--auto-restore"]);
        let headless = ok(&["--auto-restore", "--headless"]);
        let window = ok(&["--auto-restore", "--window"]);
        // Windows: a window unless told otherwise. Linux (root service): headless unless told otherwise.
        assert!(wants_window(&plain, Os::Windows) && !wants_window(&headless, Os::Windows) && wants_window(&window, Os::Windows));
        assert!(!wants_window(&plain, Os::Linux) && !wants_window(&headless, Os::Linux) && wants_window(&window, Os::Linux));
        for (v, why) in [(&["--auto-restore", "--headless", "--window"][..], "exclude each other"), (&["--auto-restore", "--window", "--window"], "twice")] {
            assert!(parse(args(v)).unwrap_err().contains(why), "{v:?}");
        }
    }

    #[test]
    fn user_names_are_plain() {
        for ok in ["bob", "alper.serin", "a_b-c", "User1", "x"] {
            assert!(valid_user_name(ok), "{ok}");
        }
        for bad in ["", "-x", ".x", "a b", "a:b", "a/b", "a\\b", "a;b", "$(id)", &"a".repeat(65)] {
            assert!(!valid_user_name(bad), "{bad:?}");
        }
    }

    fn touch(root: &Path, rel: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"{}").unwrap();
    }

    #[test]
    fn auto_discovery_finds_the_bundle_next_to_the_executable() {
        // X:\PRE_RECOVERY\PRE.exe with manifest.json beside it (the normal case).
        let tmp = tempfile::tempdir().unwrap();
        let bundle_dir = tmp.path().join("PRE_RECOVERY");
        touch(&bundle_dir, BUNDLE_MANIFEST_FILE);
        assert_eq!(discover_bundle(&bundle_dir).unwrap(), bundle_dir);

        // X:\PRE.exe at the drive root: \PRE_RECOVERY\ beside it.
        assert_eq!(discover_bundle(tmp.path()).unwrap(), bundle_dir);
    }

    #[test]
    fn auto_discovery_supports_the_legacy_postformatbackup_layout() {
        // Agent copied to X:\PostFormatBackup\, backups in timestamped sub-folders: newest wins.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("PostFormatBackup");
        touch(&root, &format!("20260101-000000/{MANIFEST_FILE}"));
        touch(&root, &format!("20261111-120000/{MANIFEST_FILE}"));
        let newest = root.join("20261111-120000");
        assert_eq!(discover_bundle(&root).unwrap(), newest, "exe inside PostFormatBackup");
        assert_eq!(discover_bundle(tmp.path()).unwrap(), newest, "exe at the drive root");

        // Exe inside one legacy timestamp folder.
        assert_eq!(discover_bundle(&newest).unwrap(), newest);
    }

    #[test]
    fn a_bundle_wins_over_a_legacy_backup_and_nothing_found_is_explained() {
        let tmp = tempfile::tempdir().unwrap();
        touch(tmp.path(), &format!("PostFormatBackup/20261111-120000/{MANIFEST_FILE}"));
        touch(tmp.path(), &format!("PRE_RECOVERY/{BUNDLE_MANIFEST_FILE}"));
        assert_eq!(discover_bundle(tmp.path()).unwrap(), tmp.path().join("PRE_RECOVERY"));

        let empty = tempfile::tempdir().unwrap();
        let err = discover_bundle(empty.path()).unwrap_err();
        assert!(err.contains("PRE_RECOVERY") && err.contains("PostFormatBackup") && err.contains("--bundle"), "{err}");
        // An unrelated folder with a stray file is not a backup.
        touch(empty.path(), "readme.txt");
        assert!(discover_bundle(empty.path()).is_err());
    }

    #[test]
    fn invocation_uses_the_given_bundle_or_discovers_one() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_dir = tmp.path().join("PRE_RECOVERY");
        touch(&bundle_dir, BUNDLE_MANIFEST_FILE);
        let elsewhere = tempfile::tempdir().unwrap();

        // Discovery.
        let inv = plan_invocation(&CliArgs::default(), &bundle_dir, Os::Windows, Some("alper")).unwrap();
        assert_eq!((inv.bundle_dir.clone(), inv.dry_run, inv.target_user.clone()), (bundle_dir.clone(), false, None));

        // --bundle wins over the exe's neighbourhood, and accepts the folder or its manifest.
        for given in [bundle_dir.clone(), bundle_dir.join(BUNDLE_MANIFEST_FILE)] {
            let args = CliArgs { bundle: Some(given), dry_run: true, ..Default::default() };
            let inv = plan_invocation(&args, elsewhere.path(), Os::Windows, None).unwrap();
            assert_eq!((inv.bundle_dir, inv.dry_run), (bundle_dir.clone(), true));
        }
        let bad = CliArgs { bundle: Some(elsewhere.path().to_path_buf()), ..Default::default() };
        assert!(plan_invocation(&bad, &bundle_dir, Os::Windows, None).unwrap_err().contains("not a backup folder"));
        assert!(plan_invocation(&CliArgs::default(), elsewhere.path(), Os::Windows, None).is_err());
    }

    #[test]
    fn target_user_rules_follow_the_operating_system() {
        let tmp = tempfile::tempdir().unwrap();
        touch(tmp.path(), BUNDLE_MANIFEST_FILE);
        let with_user = |u: Option<&str>| CliArgs { target_user: u.map(Into::into), ..Default::default() };

        // Linux (root service): the user is mandatory.
        assert!(plan_invocation(&with_user(None), tmp.path(), Os::Linux, None).unwrap_err().contains("--target-user"));
        assert_eq!(plan_invocation(&with_user(Some("bob")), tmp.path(), Os::Linux, Some("root")).unwrap().target_user.as_deref(), Some("bob"));

        // Windows: optional, but only the signed-in user is possible.
        assert!(plan_invocation(&with_user(None), tmp.path(), Os::Windows, Some("alper")).is_ok());
        assert!(plan_invocation(&with_user(Some("ALPER")), tmp.path(), Os::Windows, Some("alper")).is_ok());
        let err = plan_invocation(&with_user(Some("someone")), tmp.path(), Os::Windows, Some("alper")).unwrap_err();
        assert!(err.contains("not the signed-in user"), "{err}");
    }

    #[test]
    fn the_generated_answer_files_call_exactly_this_interface() {
        // autounattend.xml and the Linux first-boot script must stay in step with the parser.
        let xml = crate::unattend::autounattend::generate(&Default::default()).unwrap();
        assert!(xml.contains("--auto-restore") && xml.contains("PRE_RECOVERY"));
        let script = crate::unattend::linux_export::first_boot_script(true);
        let line = script.lines().find(|l| l.trim_start().starts_with("\"$BIN\" --auto-restore")).unwrap().trim().replace("\"$BIN\"", "PRE");
        let parsed = ok(&line.replace("\"$BUNDLE\"", "/b").replace("\"$PRE_USER\"", "bob").split_whitespace().collect::<Vec<_>>()[1..]);
        assert_eq!(parsed, CliArgs { dry_run: true, bundle: Some(PathBuf::from("/b")), target_user: Some("bob".into()), ..Default::default() });
    }
}
