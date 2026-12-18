//! Pipeline tests: mocks and `tempfile` directories only. No registry, EFI, network, winget or
//! package manager is ever touched.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::*;
use crate::boot_guard::mock::MockBootOps;
use crate::boot_guard::BootEntry;
use crate::manifest::{self, BlobSummary, ManifestApp, ManifestCustomPath, OsTarget};
use crate::registry::mock::MockRegistry;
use crate::registry::{RegistryData, RegistryValue};

type Log = Rc<RefCell<Vec<String>>>;

// ---- Mocks --------------------------------------------------------------------------------

struct MockNet {
    script: RefCell<VecDeque<bool>>,
    default: bool,
    probes: Cell<u32>,
    log: Log,
}

impl MockNet {
    fn new(log: &Log, offline_probes: usize) -> Self {
        MockNet { script: RefCell::new(vec![false; offline_probes].into()), default: true, probes: Cell::new(0), log: log.clone() }
    }
}

impl NetProbe for MockNet {
    fn online(&self) -> bool {
        self.probes.set(self.probes.get() + 1);
        let v = self.script.borrow_mut().pop_front().unwrap_or(self.default);
        self.log.borrow_mut().push(format!("net:{v}"));
        v
    }
}

#[derive(Default)]
struct MockClock {
    now: Cell<Duration>,
    sleeps: RefCell<Vec<Duration>>,
    /// Sets the cancel flag from the n-th sleep on (simulates Ctrl-C while waiting).
    cancel_at_sleep: Cell<Option<usize>>,
    /// Runs on every pause (simulates the user pressing a button while the pipeline waits).
    on_sleep: RefCell<Option<Box<dyn Fn()>>>,
}

impl Clock for MockClock {
    fn now(&self) -> Duration {
        self.now.get()
    }
    fn sleep(&self, d: Duration, cancel: &AtomicBool) {
        self.sleeps.borrow_mut().push(d);
        self.now.set(self.now.get() + d);
        if let Some(hook) = self.on_sleep.borrow().as_ref() {
            hook();
        }
        if self.cancel_at_sleep.get().is_some_and(|n| self.sleeps.borrow().len() >= n) {
            cancel.store(true, Ordering::SeqCst);
        }
    }
}

struct MockInstaller {
    log: Log,
    apt_batch: usize,
    /// id -> how many attempts still fail.
    failures: RefCell<HashMap<String, u32>>,
    batches: RefCell<Vec<(Pm, Vec<String>)>>,
    /// `<pm>:<id>` that no source has (NotFound).
    missing: RefCell<Vec<String>>,
}

impl MockInstaller {
    fn new(log: &Log) -> Self {
        MockInstaller { log: log.clone(), apt_batch: 2, failures: RefCell::default(), batches: RefCell::default(), missing: RefCell::default() }
    }
    fn missing(self, pm_id: &str) -> Self {
        self.missing.borrow_mut().push(pm_id.into());
        self
    }
    fn failing(self, id: &str, times: u32) -> Self {
        self.failures.borrow_mut().insert(id.into(), times);
        self
    }
}

impl Installer for MockInstaller {
    fn version(&self) -> Result<String, String> {
        Ok("mock".into())
    }
    fn install(&self, id: &str) -> (InstallStatus, String) {
        self.install_batch(Pm::Winget, &[id.to_string()]).remove(0)
    }
    fn max_batch(&self, pm: Pm) -> usize {
        if pm == Pm::Apt { self.apt_batch } else { 1 }
    }
    fn install_batch(&self, pm: Pm, ids: &[String]) -> Vec<(InstallStatus, String)> {
        self.batches.borrow_mut().push((pm, ids.to_vec()));
        let mut failures = self.failures.borrow_mut();
        ids.iter()
            .map(|id| {
                self.log.borrow_mut().push(format!("install:{id}"));
                if self.missing.borrow().contains(&format!("{pm:?}:{id}")) {
                    return (InstallStatus::NotFound, "no package found".to_string());
                }
                match failures.get_mut(id) {
                    Some(n) if *n > 0 => {
                        *n -= 1;
                        (InstallStatus::Failed, "network error".to_string())
                    }
                    _ => (InstallStatus::Installed, "ok".to_string()),
                }
            })
            .collect()
    }
}

struct MockExt {
    log: Log,
    failures: RefCell<HashMap<String, u32>>,
}

impl ExtensionInstaller for MockExt {
    fn install(&self, id: &str) -> (InstallStatus, String) {
        self.log.borrow_mut().push(format!("ext:{id}"));
        let mut failures = self.failures.borrow_mut();
        match failures.get_mut(id) {
            Some(n) if *n > 0 => {
                *n -= 1;
                (InstallStatus::Failed, "marketplace unreachable".into())
            }
            _ => (InstallStatus::Installed, "ok".into()),
        }
    }
}

#[derive(Default)]
struct MockFs {
    adopted: RefCell<Vec<(PathBuf, PathBuf)>>,
    ssh: RefCell<Vec<PathBuf>>,
}

impl TargetFs for MockFs {
    fn adopt(&self, home: &Path, target: &Path) -> Result<(), String> {
        self.adopted.borrow_mut().push((home.to_path_buf(), target.to_path_buf()));
        Ok(())
    }
    fn secure_ssh(&self, dir: &Path) -> Result<(), String> {
        self.ssh.borrow_mut().push(dir.to_path_buf());
        Ok(())
    }
}

struct World {
    controls: Rc<Controls>,
    log: Log,
    net: MockNet,
    clock: MockClock,
    installer: MockInstaller,
    ext: MockExt,
    registry: MockRegistry,
    fs: MockFs,
}

impl World {
    fn new() -> Self {
        Self::offline_first(0)
    }

    fn offline_first(n: usize) -> Self {
        let log: Log = Rc::default();
        World {
            controls: Rc::default(),
            net: MockNet::new(&log, n),
            clock: MockClock::default(),
            installer: MockInstaller::new(&log),
            ext: MockExt { log: log.clone(), failures: RefCell::default() },
            registry: MockRegistry::default(),
            fs: MockFs::default(),
            log,
        }
    }

    fn deps<'a>(&'a self, boot: Option<&'a dyn BootOps>) -> Deps<'a> {
        Deps { controls: &*self.controls, installer: &self.installer, extensions: &self.ext, net: &self.net, clock: &self.clock, boot, registry: &self.registry, fs: &self.fs }
    }

    fn installs(&self) -> Vec<String> {
        self.log.borrow().iter().filter_map(|l| l.strip_prefix("install:")).map(String::from).collect()
    }

    fn ext_installs(&self) -> Vec<String> {
        self.log.borrow().iter().filter_map(|l| l.strip_prefix("ext:")).map(String::from).collect()
    }
}

// ---- Fixture bundle -------------------------------------------------------------------------

#[derive(Default, Clone, Copy)]
struct Spec {
    legacy: bool,
    registry: bool,
    /// No `vscode_extensions` in the manifest; the ids are only in an `extensions.json` inside a blob.
    ext_in_blob: bool,
    /// Apps for the fallback chain: scoop-only, winget with a scoop fallback, portable, hopeless.
    fallbacks: bool,
}

struct Fx {
    _root: tempfile::TempDir,
    dir: PathBuf,
    sandbox: PathBuf,
    src: PathBuf,
}

fn put(root: &Path, rel: &str, data: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    if !root.exists() {
        return BTreeMap::new();
    }
    walkdir::WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| (e.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), fs::read(e.path()).unwrap()))
        .collect()
}

fn never() -> AtomicBool {
    AtomicBool::new(false)
}

const OLD_PROFILE: &str = r"C:\Users\OldUser";

fn build(spec: Spec) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let src = root.join("src");
    put(&src, "code/settings.json", b"{\"editor.fontSize\": 14}");
    put(&src, "code/keybindings.json", b"[]");
    put(&src, "code/snippets/rust.json", b"{}");
    put(&src, "code/snippets/helper.dll", b"MZ");
    put(&src, "code/globalStorage/state.vscdb", &[7u8; 9000]);
    put(&src, "code/History/x.json", b"{}");
    put(&src, "gitconfig", b"[user]\n\tname = Test\n");
    put(&src, "ssh/id_ed25519", b"PRIVATE KEY");
    put(&src, "ssh/config", b"Host *\n");
    put(&src, "ssh/id_rsa.ppk", b"putty key");
    put(&src, "thesis/ch1.md", b"# one");
    put(&src, "thesis/Temp/notes.txt", b"keep");
    put(&src, "thesis/setup.exe", b"MZ");
    put(&src, "vscode-ext/extensions.json", br#"[{"identifier":{"id":"ms-python.python"}},{"identifier":{"id":"redhat.vscode-yaml"}}]"#);

    let dir = root.join("bundle");
    let blob_dir = if spec.legacy { dir.clone() } else { dir.join("blobs") };
    fs::create_dir_all(&blob_dir).unwrap();
    let pack = |from: &str, blob: &str| {
        let st = compressor::write_blob(&src.join(from), &[], &blob_dir.join(blob), compressor::PART_SIZE, &never(), &mut |_, _| {}).unwrap();
        let strip = |h: Option<String>| if spec.legacy { None } else { h };
        BlobSummary {
            original_size_bytes: st.original_bytes,
            compressed_size_bytes: st.compressed_bytes,
            file_count: st.file_count,
            blob_parts: st.parts.into_iter().map(|p| BlobPart { blake3: strip(p.blake3), ..p }).collect(),
            blake3: strip(st.blake3),
        }
    };
    let app = |id: Option<&str>, name: &str, cfg: Option<&str>, blob: Option<&str>, stats: BlobSummary| ManifestApp {
        id: id.map(Into::into),
        name: name.into(),
        version: None,
        config_path: cfg.map(Into::into),
        blob_file: blob.map(Into::into),
        excludes: vec![],
        stats,
        source: Default::default(),
    };
    let mut apps = vec![
        app(Some("Microsoft.VisualStudioCode"), "VS Code", Some(r"%APPDATA%\Code\User"), Some("app_code.bin"), pack("code", "app_code.bin")),
        app(Some("Git.Git"), "Git", Some(r"%USERPROFILE%\.gitconfig"), Some("app_git.bin"), pack("gitconfig", "app_git.bin")),
        app(None, "SSH keys", Some(r"%USERPROFILE%\.ssh"), Some("app_ssh.bin"), pack("ssh", "app_ssh.bin")),
        app(Some("Notepad++.Notepad++"), "Notepad++", None, None, BlobSummary::default()),
        app(Some("7zip.7zip"), "7-Zip", None, None, BlobSummary::default()),
        app(None, "Some Tool", None, None, BlobSummary::default()),
    ];
    if spec.fallbacks {
        use crate::manifest::AppSource;
        use crate::pkgsource::InstallSource;
        let with = |mut a: ManifestApp, s: AppSource| {
            a.source = s;
            a
        };
        let none = || BlobSummary::default();
        apps.push(with(app(None, "Scoop Only", None, None, none()), AppSource { scoop_id: Some("extras/scooponly".into()), ..Default::default() }));
        apps.push(with(app(Some("Gone.Winget"), "Gone From Winget", None, None, none()), AppSource { scoop_id: Some("gone".into()), choco_id: Some("gone".into()), ..Default::default() }));
        apps.push(with(
            app(None, "My Portable", None, None, none()),
            AppSource { install_source: Some(InstallSource::Portable), portable_path: Some(r"D:\Tools\MyPortable".into()), ..Default::default() },
        ));
        apps.push(with(app(None, "Flaky", None, None, none()), AppSource { scoop_id: Some("flaky".into()), ..Default::default() }));
        apps.push(with(app(None, "Nowhere", None, None, none()), AppSource { scoop_id: Some("nowhere".into()), choco_id: Some("nowhere".into()), ..Default::default() }));
    }
    if spec.ext_in_blob {
        apps.push(app(None, "VS Code extensions", Some(r"%USERPROFILE%\.vscode\extensions"), Some("app_ext.bin"), pack("vscode-ext", "app_ext.bin")));
    }
    let mut m = BackupManifest {
        manifest_version: if spec.legacy { "1.0".into() } else { MANIFEST_VERSION_BUNDLE.into() },
        created_at: "2026-11-28T00:00:00Z".into(),
        os: "Windows".into(),
        user_profile: Some(OLD_PROFILE.into()),
        target_os: (!spec.legacy).then(|| OsTarget { family: "windows".into(), arch: "x86_64".into(), version: None }),
        apps,
        custom_paths: vec![ManifestCustomPath {
            original_path: format!(r"{OLD_PROFILE}\Documents\thesis"),
            blob_file: "data_thesis.bin".into(),
            stats: pack("thesis", "data_thesis.bin"),
        }],
        vscode_extensions: if spec.ext_in_blob { vec![] } else { vec!["ms-python.python".into(), "rust-lang.rust-analyzer".into(), "bad id".into()] },
        ..Default::default()
    };
    if spec.registry {
        m.registry = vec![RegistryEntry {
            key: r"HKCU\Software\Acme\App".into(),
            values: vec![RegistryValue { name: "Count".into(), data: RegistryData::Dword(7) }],
        }];
    }
    manifest::write(&dir, &m).unwrap();
    Fx { sandbox: root.join("sandbox"), dir, src, _root: tmp }
}

fn linux_env() -> TargetEnv {
    TargetEnv { os: Os::Linux, linux_home: Some("/home/bob".into()), linux_pm: Some(LinuxPm::Apt), flatpak: true, snap: false }
}

fn options(fx: &Fx, target: TargetEnv) -> PipelineOptions {
    let mut o = PipelineOptions::new(fx.dir.clone(), target);
    o.sandbox_root = Some(fx.sandbox.clone());
    o
}

fn run_with(w: &World, o: &PipelineOptions) -> (Result<PipelineReport, PipelineError>, Vec<TelemetryEvent>) {
    run_with_boot(w, o, None)
}

fn run_with_boot(w: &World, o: &PipelineOptions, boot: Option<&dyn BootOps>) -> (Result<PipelineReport, PipelineError>, Vec<TelemetryEvent>) {
    let mut events = Vec::new();
    let result = run(o, &w.deps(boot), &never(), &mut |e| events.push(e));
    (result, events)
}

fn win_sandboxed(fx: &Fx, template: &str) -> PathBuf {
    restore::sandbox_path(&fx.sandbox, &restore::resolve_template(template).unwrap())
}

fn linux_sandboxed(fx: &Fx, rel: &str) -> PathBuf {
    rel.split('/').fold(fx.sandbox.join("home").join("bob"), |p, c| p.join(c))
}

fn corrupt(file: &Path) {
    let mut bytes = fs::read(file).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0x5A; // same length, one changed byte
    fs::write(file, bytes).unwrap();
}

// ---- 1. The blake3 gate ---------------------------------------------------------------------

#[test]
fn a_damaged_chunk_aborts_before_anything_is_written_or_run_and_is_named() {
    let fx = build(Spec { registry: true, ..Default::default() });
    corrupt(&fx.dir.join("blobs").join("app_ssh.bin"));
    let w = World::new();
    let o = options(&fx, TargetEnv::windows());

    let (result, events) = run_with(&w, &o);
    let err = result.unwrap_err();
    assert!(matches!(err, PipelineError::Gate(_)), "{err}");
    assert!(err.to_string().contains("app_ssh.bin: blake3 mismatch") && err.to_string().contains("nothing was written"), "{err}");
    assert!(!err.to_string().contains("app_git.bin"), "only the damaged chunk is named");

    assert!(!fx.sandbox.exists(), "no file may be written");
    assert!(w.installs().is_empty() && w.ext_installs().is_empty(), "no package or extension command");
    assert!(w.registry.writes.borrow().is_empty(), "no registry key");
    assert_eq!(w.net.probes.get(), 0, "the network is not even probed");
    assert!(events.iter().all(|e| e.track == Track::Gate));
    assert!(events.last().is_some_and(|e| e.state == ItemState::Failed));
}

#[test]
fn a_damaged_boot_snapshot_file_also_stops_everything_before_the_esp_is_touched() {
    let fx = build(Spec::default());
    let esp = tempfile::tempdir().unwrap();
    dual_boot_esp(esp.path());
    let ops = MockBootOps::new(esp.path(), Some("ABCD-1234"));
    boot_snapshot::take_snapshot(&ops, &fx.dir, &never()).unwrap();
    fs::write(boot_snapshot::backup_file(&fx.dir, "ubuntu", "grub.cfg"), b"search --fs-uuid --set=root abcX").unwrap();

    let fresh = tempfile::tempdir().unwrap();
    let target_ops = MockBootOps::new(fresh.path(), Some("1111-FFFF"));
    let w = World::new();
    let (result, _) = run_with_boot(&w, &options(&fx, TargetEnv::windows()), Some(&target_ops));
    let err = result.unwrap_err();
    assert!(err.to_string().contains("grub.cfg"), "{err}");
    assert_eq!(target_ops.mounts.get(), 0);
    assert!(tree(fresh.path()).is_empty() && !fx.sandbox.exists());
}

#[test]
fn a_missing_chunk_and_a_2_0_manifest_without_checksums_are_gate_failures() {
    let fx = build(Spec::default());
    fs::remove_file(fx.dir.join("blobs").join("app_git.bin")).unwrap();
    let (result, _) = run_with(&World::new(), &options(&fx, TargetEnv::windows()));
    assert!(result.unwrap_err().to_string().contains("app_git.bin: cannot be read"));

    let fx = build(Spec::default());
    let mut m = restore::load_manifest(&fx.dir).unwrap();
    m.apps[0].stats.blake3 = None;
    manifest::write(&fx.dir, &m).unwrap();
    let (result, _) = run_with(&World::new(), &options(&fx, TargetEnv::windows()));
    assert!(result.unwrap_err().to_string().contains("app_code.bin: the manifest records no checksum"));
}

#[test]
fn legacy_backups_have_no_checksums_so_the_decode_check_is_the_protection() {
    let fx = build(Spec { legacy: true, ..Default::default() });
    let w = World::new();
    let (result, _) = run_with(&w, &options(&fx, TargetEnv::windows()));
    let report = result.unwrap();
    assert!(report.gate.legacy_unchecked && report.gate.chunks_verified == 0);
    assert!(report.files.iter().all(|f| f.status == Status::Done));

    let fx = build(Spec { legacy: true, ..Default::default() });
    corrupt(&fx.dir.join("data_thesis.bin"));
    let w = World::new();
    let err = run_with(&w, &options(&fx, TargetEnv::windows())).0.unwrap_err();
    assert!(matches!(err, PipelineError::Gate(_)) && err.to_string().contains("nothing was changed"), "{err}");
    assert!(!fx.sandbox.exists() && w.installs().is_empty());
}

// ---- 2. Windows to Windows -----------------------------------------------------------------

#[test]
fn same_os_windows_restores_files_in_track_a_and_installs_in_track_b() {
    let fx = build(Spec { registry: true, ..Default::default() });
    let w = World::new();
    let (result, events) = run_with(&w, &options(&fx, TargetEnv::windows()));
    let report = result.unwrap();

    assert_eq!((report.source_os, report.target_os), (Os::Windows, Os::Windows));
    assert_eq!(report.gate.chunks_verified, 4); // four blobs (agent-less bundle)
    assert!(!report.gate.legacy_unchecked);
    assert!(report.files.iter().all(|f| f.status == Status::Done && f.files_filtered == 0), "{:#?}", report.files);

    // Same OS: nothing is filtered, every file comes back byte for byte.
    assert_eq!(tree(&win_sandboxed(&fx, r"%APPDATA%\Code\User")), tree(&fx.src.join("code")));
    assert_eq!(fs::read(win_sandboxed(&fx, r"%USERPROFILE%\.gitconfig")).unwrap(), fs::read(fx.src.join("gitconfig")).unwrap());
    let profile = std::env::var("USERPROFILE").unwrap();
    let thesis = restore::sandbox_path(&fx.sandbox, &Path::new(&profile).join(r"Documents\thesis"));
    assert_eq!(tree(&thesis), tree(&fx.src.join("thesis")));

    // winget ids, once each, in manifest order; unmapped apps are listed for manual install.
    assert_eq!(w.installs(), ["Microsoft.VisualStudioCode", "Git.Git", "Notepad++.Notepad++", "7zip.7zip"]);
    assert!(report.packages.iter().any(|p| p.label == "Some Tool" && p.status == Status::Skipped));
    assert_eq!(w.ext_installs(), ["ms-python.python", "rust-lang.rust-analyzer"]);
    assert!(report.extensions.iter().any(|e| e.label == "bad id" && e.status == Status::Skipped));
    assert!(!report.has_failures());

    // A sandbox restore never touches the registry.
    assert!(w.registry.writes.borrow().is_empty());
    assert!(report.registry.iter().all(|r| r.status == Status::Skipped && r.detail.contains("sandbox")));

    // Event order: gate, then every Track A event, then Track B, ending with `finished`.
    let first_b = events.iter().position(|e| e.track == Track::B).unwrap();
    assert!(events[..first_b].iter().all(|e| e.track != Track::B));
    assert!(events[..first_b].iter().any(|e| e.track == Track::A && e.stage == Stage::Files && e.state == ItemState::Done));
    assert!(events[first_b..].iter().all(|e| e.track == Track::B));
    assert_eq!(events.last().map(|e| e.stage), Some(Stage::Finished));
    // ... and no install was started before Track A finished its file work.
    let last_a = events.iter().rposition(|e| e.track == Track::A).unwrap();
    assert!(last_a < first_b);
}

#[test]
fn packages_fall_back_from_winget_to_scoop_to_chocolatey_and_the_rest_go_to_the_manual_list() {
    let fx = build(Spec { fallbacks: true, ..Default::default() });
    let mut w = World::new();
    w.installer = MockInstaller::new(&w.log).failing("flaky", 99).missing("Winget:Gone.Winget").missing("Scoop:gone").missing("Scoop:nowhere").missing("Choco:nowhere");
    let (result, _) = run_with(&w, &options(&fx, TargetEnv::windows()));
    let report = result.unwrap();

    let log = w.installs();
    // Scoop-only app goes straight to scoop; the winget miss walks the chain and stops at chocolatey.
    assert!(log.contains(&"extras/scooponly".to_string()));
    let gone: Vec<&String> = log.iter().filter(|l| l.as_str() == "Gone.Winget" || l.as_str() == "gone").collect();
    assert_eq!(gone, ["Gone.Winget", "gone", "gone"]);
    let by = |name: &str| report.packages.iter().find(|p| p.label.starts_with(name)).unwrap_or_else(|| panic!("{name} missing in {:#?}", report.packages));
    assert_eq!(by("Gone From Winget").status, Status::Done);
    assert!(by("Gone From Winget").detail.contains("winget: not found") && by("Gone From Winget").detail.contains("chocolatey: installed"), "{}", by("Gone From Winget").detail);

    // A portable app is not installed at all and not "manual".
    assert_eq!(by("My Portable").status, Status::Done);
    assert!(!log.iter().any(|l| l.contains("MyPortable")));

    // A real failure retries the whole chain: three attempts in all (the first one included).
    assert_eq!(log.iter().filter(|l| l.as_str() == "flaky").count(), 3);
    assert_eq!((by("Flaky").status, by("Flaky").attempts), (Status::Failed, 3));
    assert_eq!(by("Nowhere").attempts, 1);

    // Nobody has "Nowhere": no retries (NotFound), and it is on the manual list with the reason.
    assert_eq!(log.iter().filter(|l| l.as_str() == "nowhere").count(), 2); // scoop + choco, once each
    assert_eq!(by("Nowhere").status, Status::Failed);
    let names: Vec<&str> = report.manual.iter().map(|m| m.name.as_str()).collect();
    assert!(names.contains(&"Nowhere") && names.contains(&"Some Tool") && names.contains(&"Flaky"), "{names:?}");
    assert!(!names.contains(&"My Portable") && !names.contains(&"Gone From Winget") && !names.contains(&"Scoop Only"));
    assert!(report.manual.iter().find(|m| m.name == "Nowhere").unwrap().reason.contains("not found"));
}

#[test]
fn scoop_and_chocolatey_ids_are_not_translated_to_linux_and_end_up_on_the_manual_list() {
    let fx = build(Spec { fallbacks: true, ..Default::default() });
    let w = World::new();
    let report = run_with(&w, &options(&fx, linux_env())).0.unwrap();
    assert!(report.manual.iter().any(|m| m.name == "Scoop Only" && m.reason.contains("Windows package manager")), "{:#?}", report.manual);
    assert!(report.manual.iter().any(|m| m.name == "My Portable"));
    assert!(!w.installs().iter().any(|i| i.contains("scooponly")));
}

/// A bundle made on Linux with only package entries (no files): the restore planning is the point.
fn linux_package_bundle(sources: &[(&str, Pm, &str)]) -> Fx {
    use crate::manifest::AppSource;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let dir = root.join("backup");
    fs::create_dir_all(&dir).unwrap();
    let apps = sources
        .iter()
        .map(|(name, pm, id)| ManifestApp {
            id: None,
            name: (*name).into(),
            version: None,
            config_path: None,
            blob_file: None,
            excludes: vec![],
            stats: BlobSummary::default(),
            source: AppSource { install_source: Some(crate::linux_scan::source_of(*pm)), pm: Some(*pm), pm_id: Some((*id).into()), ..Default::default() },
        })
        .collect();
    let m = BackupManifest {
        manifest_version: "1.0".into(),
        created_at: "2026-12-19T00:00:00Z".into(),
        os: "linux".into(),
        user_profile: Some("/home/bob".into()),
        apps,
        ..Default::default()
    };
    manifest::write(&dir, &m).unwrap();
    Fx { sandbox: root.join("sandbox"), dir, src: root.join("src"), _root: tmp }
}

#[test]
fn linux_packages_are_restored_by_their_own_manager_and_missing_managers_go_to_the_manual_list() {
    let fx = linux_package_bundle(&[
        ("git", Pm::Apt, "git"),
        ("vim", Pm::Apt, "vim"),
        ("Firefox", Pm::Flatpak, "org.mozilla.firefox"),
        ("code", Pm::Snap, "code"),
        ("neovim", Pm::Pacman, "neovim"),
    ]);
    let mut env = linux_env(); // apt + flatpak, no snap, no pacman
    env.snap = false;
    let w = World::new();
    let report = run_with(&w, &options(&fx, env.clone())).0.unwrap();
    assert_eq!((report.source_os, report.target_os), (Os::Linux, Os::Linux));

    // apt packages share one batch; flatpak has its own; nothing runs for snap and pacman.
    let batches = w.installer.batches.borrow().clone();
    assert!(batches.contains(&(Pm::Apt, vec!["git".to_string(), "vim".to_string()])), "{batches:?}");
    assert!(batches.iter().any(|(pm, ids)| *pm == Pm::Flatpak && ids == &["org.mozilla.firefox".to_string()]));
    assert!(!batches.iter().any(|(pm, _)| matches!(pm, Pm::Snap | Pm::Pacman)));
    assert_eq!(report.packages.iter().filter(|p| p.status == Status::Done).count(), 3);

    let manual: Vec<&str> = report.manual.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(manual, ["code", "neovim"]);
    assert!(report.manual.iter().all(|m| m.reason.contains("not available on this system")), "{:#?}", report.manual);

    // With snap present the snap package installs too.
    env.snap = true;
    let w = World::new();
    let report = run_with(&w, &options(&fx, env)).0.unwrap();
    assert!(w.installs().contains(&"code".to_string()));
    assert_eq!(report.manual.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["neovim"]);
}

#[test]
fn linux_packages_do_not_pretend_to_exist_on_windows() {
    let fx = linux_package_bundle(&[("git", Pm::Apt, "git")]);
    let w = World::new();
    let report = run_with(&w, &options(&fx, TargetEnv::windows())).0.unwrap();
    assert!(w.installs().is_empty());
    assert_eq!(report.manual.len(), 1);
    assert!(report.manual[0].reason.contains("no installable equivalent"));
}

#[test]
fn restore_targets_on_boot_and_mount_paths_are_refused_even_inside_a_sandbox_or_behind_dot_dot() {
    let sandbox = Path::new("/tmp/pre-sandbox");
    for nominal in ["/etc/fstab", "/boot/efi/EFI/x", "/home/bob/../../etc/crypttab", "/etc/default/grub", "/proc/1/mem", "/dev/sda", "/sys/x"] {
        assert!(guard_target(Os::Linux, nominal, &sandbox.join("x")).is_err(), "{nominal}");
        // The sandbox does not hide the manifest's real destination.
        assert!(guard_target(Os::Linux, nominal, Path::new("/tmp/pre-sandbox/safe")).is_err(), "{nominal} (sandboxed)");
    }
    // The real landing place is checked as well: a target that is itself protected is refused.
    assert!(guard_target(Os::Linux, "/home/bob/.config", Path::new("/boot/efi/x")).is_err());
    for ok in ["/home/bob/.config/app", "/home/bob/.bashrc", "/etc/hosts"] {
        assert!(guard_target(Os::Linux, ok, Path::new("/tmp/pre-sandbox/x")).is_ok(), "{ok}");
    }
    // Windows targets have their own rules.
    assert!(guard_target(Os::Windows, "/etc/fstab", Path::new("x")).is_ok());
}

#[test]
fn a_manifest_that_aims_at_etc_fstab_through_dot_dot_blocks_the_whole_restore_and_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("backup");
    fs::create_dir_all(&dir).unwrap();
    put(tmp.path(), "src/fstab", b"UUID=evil / ext4 defaults 0 1\n");
    let never = AtomicBool::new(false);
    let st = crate::compressor::write_blob(&tmp.path().join("src/fstab"), &[], &dir.join("data_fstab.bin"), crate::compressor::PART_SIZE, &never, &mut |_, _| {}).unwrap();
    let stats = BlobSummary { original_size_bytes: st.original_bytes, compressed_size_bytes: st.compressed_bytes, file_count: st.file_count, blob_parts: vec![], blake3: None };
    let m = BackupManifest {
        manifest_version: "1.0".into(),
        created_at: "2026-12-19T00:00:00Z".into(),
        os: "linux".into(),
        user_profile: Some("/home/bob".into()),
        custom_paths: vec![ManifestCustomPath { original_path: "/home/bob/../../etc/fstab".into(), blob_file: "data_fstab.bin".into(), stats }],
        ..Default::default()
    };
    manifest::write(&dir, &m).unwrap();
    let fx = Fx { sandbox: tmp.path().join("sandbox"), dir, src: tmp.path().join("src"), _root: tmp };
    let err = run_with(&World::new(), &options(&fx, linux_env())).0.unwrap_err();
    assert!(matches!(err, PipelineError::Gate(_)), "{err:?}");
    assert!(err.to_string().contains("unsafe path"), "{err}");
    assert!(!fx.sandbox.exists(), "nothing was written");
}

#[test]
fn existing_files_are_kept_unless_overwriting_is_requested() {
    let fx = build(Spec::default());
    let settings = win_sandboxed(&fx, r"%APPDATA%\Code\User").join("settings.json");
    put(settings.parent().unwrap(), "settings.json", b"mine");

    let (result, _) = run_with(&World::new(), &options(&fx, TargetEnv::windows()));
    let report = result.unwrap();
    assert_eq!(fs::read(&settings).unwrap(), b"mine");
    assert_eq!(report.files[0].files_kept, 1);

    let mut o = options(&fx, TargetEnv::windows());
    o.overwrite_existing = true;
    run_with(&World::new(), &o).0.unwrap();
    assert_eq!(fs::read(&settings).unwrap(), b"{\"editor.fontSize\": 14}");
}

#[test]
fn registry_entries_are_written_for_windows_to_windows_and_dangerous_keys_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("bundle");
    fs::create_dir_all(dir.join("blobs")).unwrap();
    let value = |n: &str| RegistryValue { name: n.into(), data: RegistryData::Dword(1) };
    let m = BackupManifest {
        manifest_version: MANIFEST_VERSION_BUNDLE.into(),
        os: "Windows".into(),
        target_os: Some(OsTarget { family: "windows".into(), arch: "x86_64".into(), version: None }),
        registry: vec![
            RegistryEntry { key: r"HKCU\Software\Acme\App".into(), values: vec![value("A"), value("B")] },
            RegistryEntry { key: r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run".into(), values: vec![value("Evil")] },
            RegistryEntry { key: r"HKLM\Software\Acme".into(), values: vec![value("C")] },
        ],
        ..Default::default()
    };
    manifest::write(&dir, &m).unwrap();

    let w = World::new();
    let mut o = PipelineOptions::new(dir.clone(), TargetEnv::windows()); // no sandbox: only the mock registry is reachable
    let report = run(&o, &w.deps(None), &never(), &mut |_| {}).unwrap();
    let writes: Vec<String> = w.registry.writes.borrow().iter().map(|(k, v)| format!("{k}\\{}", v.name)).collect();
    assert_eq!(writes, [r"Software\Acme\App\A", r"Software\Acme\App\B"]);
    let statuses: Vec<Status> = report.registry.iter().map(|r| r.status).collect();
    assert_eq!(statuses, [Status::Done, Status::Skipped, Status::Skipped]);
    assert!(report.registry[1].detail.contains("refused") && report.registry[2].detail.contains("HKLM"));
    assert_eq!(w.net.probes.get(), 0, "nothing to install, so the network is never awaited");

    // A failing write is reported, not hidden.
    let mut w = World::new();
    w.registry.fail_on = Some("B".into());
    let report = run(&o, &w.deps(None), &never(), &mut |_| {}).unwrap();
    assert_eq!(report.registry[0].status, Status::Failed);
    assert!(report.has_failures());

    // Dry run: validated, nothing written.
    o.dry_run = true;
    let w = World::new();
    let report = run(&o, &w.deps(None), &never(), &mut |_| {}).unwrap();
    assert!(w.registry.writes.borrow().is_empty());
    assert_eq!(report.registry[0].status, Status::Planned);
}

// ---- 3. Windows to Linux ----------------------------------------------------------------------

#[test]
fn windows_to_linux_applies_migrate_rules_and_entry_filters() {
    let fx = build(Spec { registry: true, ..Default::default() });
    let w = World::new();
    let (result, _) = run_with(&w, &options(&fx, linux_env()));
    let report = result.unwrap();
    assert_eq!((report.source_os, report.target_os), (Os::Windows, Os::Linux));

    // VS Code: only settings, keybindings, snippets; machine state and native code stay behind.
    let code = tree(&linux_sandboxed(&fx, ".config/Code/User"));
    assert_eq!(code.keys().map(String::as_str).collect::<Vec<_>>(), ["keybindings.json", "settings.json", "snippets/rust.json"]);
    let vs = report.files.iter().find(|f| f.label == "VS Code").unwrap();
    assert_eq!((vs.status, vs.files_written, vs.files_filtered), (Status::Done, 3, 3));
    assert!(vs.skipped.iter().any(|s| s.path == "snippets/helper.dll" && s.reason.contains("OS-specific binary")), "{:?}", vs.skipped);
    assert!(vs.skipped.iter().any(|s| s.path == "globalStorage/state.vscdb" && s.reason.contains("not part of")));
    assert!(vs.target.starts_with("/home/bob/.config/Code/User"));

    // Git config goes to ~/.gitconfig.
    assert_eq!(fs::read(linux_sandboxed(&fx, ".gitconfig")).unwrap(), fs::read(fx.src.join("gitconfig")).unwrap());

    // SSH: keys move, PuTTY keys do not; permissions are tightened through the trait.
    let ssh = tree(&linux_sandboxed(&fx, ".ssh"));
    assert_eq!(ssh.keys().map(String::as_str).collect::<Vec<_>>(), ["config", "id_ed25519"]);
    assert_eq!(*w.fs.ssh.borrow(), [linux_sandboxed(&fx, ".ssh")]);
    let adopted: Vec<PathBuf> = w.fs.adopted.borrow().iter().map(|(_, t)| t.clone()).collect();
    assert!(adopted.contains(&linux_sandboxed(&fx, ".ssh")) && adopted.contains(&linux_sandboxed(&fx, ".config/Code/User")));
    assert!(w.fs.adopted.borrow().iter().all(|(h, _)| *h == fx.sandbox.join("home").join("bob")));

    // The user's own folder: nothing is dropped for its folder names (`Temp`), but a Windows binary is.
    let thesis = tree(&linux_sandboxed(&fx, "Documents/thesis"));
    assert_eq!(thesis.keys().map(String::as_str).collect::<Vec<_>>(), ["Temp/notes.txt", "ch1.md"]);

    // The Registry never crosses operating systems.
    assert!(w.registry.writes.borrow().is_empty());
    assert!(report.registry.iter().all(|r| r.status == Status::Skipped && r.detail.contains("Windows Registry")));

    // Packages: grouped by manager, batched where the installer allows it, alternatives reported.
    assert_eq!(
        *w.installer.batches.borrow(),
        [(Pm::Flatpak, vec!["com.visualstudio.code".to_string()]), (Pm::Apt, vec!["git".to_string(), "p7zip-full".to_string()])]
    );
    let np = report.packages.iter().find(|p| p.label.starts_with("Notepad++")).unwrap();
    assert_eq!(np.status, Status::Skipped);
    assert!(np.detail.contains("Alternatives"), "{}", np.detail);
    assert!(report.packages.iter().any(|p| p.label == "SSH keys" && p.detail.contains("manually")));

    // Extensions travel as ids, after VS Code itself.
    assert_eq!(w.ext_installs(), ["ms-python.python", "rust-lang.rust-analyzer"]);
    assert!(!report.has_failures(), "{report:#?}");
}

#[test]
fn nothing_is_written_outside_the_users_home_on_linux() {
    let fx = build(Spec::default());
    let mut env = linux_env();
    env.linux_home = None; // no --target-user
    let err = run_with(&World::new(), &options(&fx, env)).0.unwrap_err();
    assert!(err.to_string().contains("--target-user"), "{err}");
    assert!(!fx.sandbox.exists());

    assert!(linux_nominal("~/.config/x", &linux_env()).is_ok());
    for bad in ["~", "~/", "/etc/passwd", "~/../etc"] {
        assert!(linux_nominal(bad, &linux_env()).is_err(), "{bad}");
    }
}

#[test]
fn extension_ids_are_read_out_of_the_extensions_blob_when_the_manifest_has_no_list() {
    let fx = build(Spec { ext_in_blob: true, ..Default::default() });
    let w = World::new();
    let report = run_with(&w, &options(&fx, linux_env())).0.unwrap();
    assert_eq!(w.ext_installs(), ["ms-python.python", "redhat.vscode-yaml"]);
    // The extension folder itself is never copied across operating systems.
    assert!(report.files.iter().any(|f| f.label == "VS Code extensions" && f.status == Status::Skipped && f.detail.contains("native code")));
    assert!(!linux_sandboxed(&fx, ".vscode").exists());
}

#[test]
fn an_undetected_package_manager_is_reported_instead_of_guessed() {
    let fx = build(Spec::default());
    let mut env = linux_env();
    env.linux_pm = None;
    let w = World::new();
    let report = run_with(&w, &options(&fx, env)).0.unwrap();
    assert!(w.installs().is_empty());
    assert!(report.packages.iter().any(|p| p.status == Status::Skipped && p.detail.contains("could not be detected")));
}

// ---- 4. Track B: the 3-second poller -------------------------------------------------------------

#[test]
fn offline_means_poll_every_3_seconds_without_failing_then_install() {
    let fx = build(Spec::default());
    let w = World::offline_first(5);
    let (result, events) = run_with(&w, &options(&fx, TargetEnv::windows()));
    let report = result.unwrap();

    assert_eq!(*w.clock.sleeps.borrow(), vec![Duration::from_secs(3); 5], "one 3 s pause per failed probe, nothing else");
    assert!(!report.has_failures());
    let log = w.log.borrow();
    let first_install = log.iter().position(|l| l.starts_with("install:")).unwrap();
    assert_eq!(log[..first_install].iter().filter(|l| *l == "net:false").count(), 5);
    assert!(log[..first_install].iter().any(|l| l == "net:true"), "no package command before the first successful probe");

    let waits: Vec<_> = events.iter().filter(|e| e.state == ItemState::Waiting).collect();
    assert_eq!(waits.len(), 5);
    assert!(waits.iter().all(|e| e.track == Track::B && e.stage == Stage::WaitNetwork && e.detail.as_deref().unwrap().contains("3s")));
    // Track A finished (files on disk) before the first wait.
    let first_wait = events.iter().position(|e| e.state == ItemState::Waiting).unwrap();
    assert!(events[..first_wait].iter().any(|e| e.track == Track::A && e.state == ItemState::Done));
    assert!(win_sandboxed(&fx, r"%USERPROFILE%\.gitconfig").is_file());
}

#[test]
fn the_poller_never_gives_up_by_itself_only_cancellation_ends_it() {
    let fx = build(Spec::default());
    let mut w = World::new();
    w.net.default = false; // permanently offline
    w.clock.cancel_at_sleep.set(Some(1000));
    let cancel = AtomicBool::new(false);
    // 1000 pauses of 3 s = 50 minutes of simulated offline time, no error, no install.
    let o = options(&fx, TargetEnv::windows());
    let result = run(&o, &w.deps(None), &cancel, &mut |_| {});
    assert_eq!(result.unwrap_err(), PipelineError::Cancelled);
    assert_eq!(w.clock.sleeps.borrow().len(), 1000);
    assert!(w.clock.sleeps.borrow().iter().all(|d| *d == POLL_INTERVAL));
    assert!(w.installs().is_empty() && w.ext_installs().is_empty());
    assert!(win_sandboxed(&fx, r"%USERPROFILE%\.gitconfig").is_file(), "Track A had already restored the files");
}

#[test]
fn losing_the_network_between_batches_waits_again_instead_of_failing() {
    let fx = build(Spec::default());
    let w = World::new();
    // probe 1 (initial wait) online, probe 2 (before the first package) online, probe 3 offline, 4 online.
    *w.net.script.borrow_mut() = VecDeque::from([true, true, false, true]);
    let report = run_with(&w, &options(&fx, TargetEnv::windows())).0.unwrap();
    assert_eq!(*w.clock.sleeps.borrow(), [POLL_INTERVAL], "one 3 s pause after the probe that found it offline");
    assert!(!report.has_failures());
    assert_eq!(w.installs().len(), 4);
    let log = w.log.borrow();
    let down = log.iter().position(|l| l == "net:false").unwrap();
    assert_eq!(log[down + 1], "net:true", "the next probe comes after the pause, then installs resume");
    assert_eq!(log[down + 2], "install:Git.Git");
}

#[test]
fn failed_installs_are_retried_with_backoff_and_the_rest_continues() {
    let fx = build(Spec::default());
    let mut w = World::new();
    w.installer = MockInstaller::new(&w.log).failing("Git.Git", 2).failing("7zip.7zip", 99);
    let (result, events) = run_with(&w, &options(&fx, TargetEnv::windows()));
    let report = result.unwrap();

    let by = |name: &str| report.packages.iter().find(|p| p.label.starts_with(name)).unwrap();
    assert_eq!((by("Git").status, by("Git").attempts), (Status::Done, 3));
    assert_eq!((by("7-Zip").status, by("7-Zip").attempts), (Status::Failed, 3));
    assert_eq!((by("VS Code").status, by("Notepad++").status), (Status::Done, Status::Done));
    assert!(report.has_failures());
    assert_eq!(*w.clock.sleeps.borrow(), [5, 10, 5, 10].map(Duration::from_secs), "backoff grows per attempt");

    let retries: Vec<_> = events.iter().filter(|e| e.state == ItemState::Retrying).collect();
    assert_eq!(retries.iter().map(|e| e.attempt.unwrap()).collect::<Vec<_>>(), [(2, 3), (3, 3), (2, 3), (3, 3)]);
    assert!(retries.iter().all(|e| e.detail.as_deref() == Some("network error")));
    assert_eq!(w.ext_installs().len(), 2, "VS Code installed fine, so its extensions still go in");
}

#[test]
fn extensions_are_skipped_when_vs_code_itself_could_not_be_installed() {
    let fx = build(Spec::default());
    let mut w = World::new();
    w.installer = MockInstaller::new(&w.log).failing("Microsoft.VisualStudioCode", 99);
    let report = run_with(&w, &options(&fx, TargetEnv::windows())).0.unwrap();
    assert!(w.ext_installs().is_empty());
    assert!(report.extensions.iter().any(|e| e.label == "ms-python.python" && e.status == Status::Skipped && e.detail.contains("VS Code was not installed")));
}

#[test]
fn extension_failures_are_retried_too() {
    let fx = build(Spec::default());
    let w = World::new();
    w.ext.failures.borrow_mut().insert("ms-python.python".into(), 1);
    let report = run_with(&w, &options(&fx, TargetEnv::windows())).0.unwrap();
    let py = report.extensions.iter().find(|e| e.label == "ms-python.python").unwrap();
    assert_eq!((py.status, py.attempts), (Status::Done, 2));
}

// ---- 4b. Per-item controls and the announced to-do list ---------------------------------------------

#[test]
fn items_the_user_skipped_are_reported_and_never_installed() {
    let fx = build(Spec::default());
    let w = World::new();
    w.controls.skip("Git (Winget Git.Git)");
    w.controls.skip("ms-python.python");
    let report = run_with(&w, &options(&fx, TargetEnv::windows())).0.unwrap();

    assert_eq!(w.installs(), ["Microsoft.VisualStudioCode", "Notepad++.Notepad++", "7zip.7zip"]);
    assert_eq!(w.ext_installs(), ["rust-lang.rust-analyzer"]);
    let git = report.packages.iter().find(|p| p.label.starts_with("Git")).unwrap();
    assert_eq!((git.status, git.detail.as_str()), (Status::Skipped, "skipped by you"));
    assert!(report.extensions.iter().any(|e| e.label == "ms-python.python" && e.status == Status::Skipped && e.detail == "skipped by you"));
    assert!(!report.has_failures(), "a skip is the user's choice, not a failure");
}

#[test]
fn skip_during_the_retry_pause_ends_the_retries() {
    let fx = build(Spec::default());
    let mut w = World::new();
    w.installer = MockInstaller::new(&w.log).failing("Git.Git", 99);
    let controls = w.controls.clone();
    *w.clock.on_sleep.borrow_mut() = Some(Box::new(move || controls.skip("Git (Winget Git.Git)")));
    let (result, events) = run_with(&w, &options(&fx, TargetEnv::windows()));
    let report = result.unwrap();

    let git = report.packages.iter().find(|p| p.label.starts_with("Git")).unwrap();
    assert_eq!((git.status, git.attempts), (Status::Skipped, 1));
    assert!(git.detail.contains("skipped by you after 1 attempt") && git.detail.contains("network error"), "{}", git.detail);
    assert_eq!(w.installs().iter().filter(|i| *i == "Git.Git").count(), 1, "no second attempt");
    assert_eq!(events.iter().filter(|e| e.state == ItemState::Retrying).count(), 1);
}

#[test]
fn retry_now_skips_the_pause_and_grants_one_more_attempt() {
    let fx = build(Spec::default());
    let mut w = World::new();
    w.installer = MockInstaller::new(&w.log).failing("Git.Git", 3); // normally 3 attempts = still failing
    w.controls.retry_now("Git (Winget Git.Git)");
    let (result, events) = run_with(&w, &options(&fx, TargetEnv::windows()));
    let report = result.unwrap();

    let git = report.packages.iter().find(|p| p.label.starts_with("Git")).unwrap();
    assert_eq!((git.status, git.attempts), (Status::Done, 4));
    assert_eq!(w.clock.sleeps.borrow().len(), 2, "the first pause was skipped");
    let retries: Vec<_> = events.iter().filter(|e| e.state == ItemState::Retrying).map(|e| e.attempt.unwrap()).collect();
    assert_eq!(retries, [(2, 4), (3, 4), (4, 4)]);
}

#[test]
fn the_whole_to_do_list_is_announced_before_the_network_wait() {
    let fx = build(Spec::default());
    let w = World::offline_first(2);
    let (result, events) = run_with(&w, &options(&fx, TargetEnv::windows()));
    result.unwrap();

    let first_wait = events.iter().position(|e| e.state == ItemState::Waiting).unwrap();
    let planned = |stage: Stage| events[..first_wait].iter().filter(|e| e.track == Track::B && e.stage == stage && e.state == ItemState::Planned).count();
    assert_eq!((planned(Stage::Packages), planned(Stage::Extensions)), (4, 2));
    // Track A items are listed first too, so the UI can show every file group before work begins.
    assert!(events[..first_wait].iter().any(|e| e.track == Track::A && e.state == ItemState::Planned && e.item.as_deref() == Some("VS Code")));
}

// ---- 5. Dry run ----------------------------------------------------------------------------

#[test]
fn dry_run_verifies_and_reports_but_writes_installs_and_polls_nothing() {
    let fx = build(Spec { registry: true, ..Default::default() });
    let (esp_before, esp_after) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    dual_boot_esp(esp_before.path());
    boot_snapshot::take_snapshot(&dual_ops(esp_before.path()), &fx.dir, &never()).unwrap();
    put(esp_after.path(), "EFI/Microsoft/Boot/bootmgfw.efi", b"windows-NEW");
    let target_ops = fresh_ops(esp_after.path());
    let esp_tree = tree(esp_after.path());

    let w = World::new();
    let mut o = options(&fx, TargetEnv::windows());
    o.dry_run = true;
    o.sandbox_root = None; // dry run must be safe even against the real locations
    let (result, events) = run_with_boot(&w, &o, Some(&target_ops));
    let report = result.unwrap();

    assert!(report.dry_run);
    assert!(report.files.iter().all(|f| f.status == Status::Planned), "{:#?}", report.files);
    assert!(report.packages.iter().filter(|p| p.status != Status::Skipped).all(|p| p.status == Status::Planned));
    assert!(report.registry.iter().all(|r| r.status == Status::Planned));
    assert!(w.installs().is_empty() && w.ext_installs().is_empty());
    assert!(w.registry.writes.borrow().is_empty());
    assert_eq!(w.net.probes.get(), 0, "a rehearsal never waits for the network");
    assert!(w.clock.sleeps.borrow().is_empty());
    assert!(w.fs.adopted.borrow().is_empty() && w.fs.ssh.borrow().is_empty());
    assert!(!fx.sandbox.exists());
    assert!(events.iter().any(|e| e.state == ItemState::Planned));

    // The boot guard ran in dry-run mode: it says what it would do and writes nothing.
    let BootOutcome::Recovered(boot) = &report.boot else { panic!("{:?}", report.boot) };
    assert!(boot.dry_run && boot.dirs.iter().all(|d| d.status == recover::DirStatus::WouldRestore));
    assert_eq!(tree(esp_after.path()), esp_tree);
    assert!(target_ops.registered.borrow().is_empty());
    // The bundle itself is untouched, too.
    assert!(!fx.dir.join("boot_guard").join("fix_fstab_uuid.sh").exists());
}

// ---- 6. Boot guard in Track A -------------------------------------------------------------------

fn put_esp(root: &Path, rel: &str, data: &[u8]) {
    put(root, rel, data);
}

fn dual_boot_esp(root: &Path) {
    put_esp(root, "EFI/Microsoft/Boot/bootmgfw.efi", b"windows-OLD");
    put_esp(root, "EFI/ubuntu/shimx64.efi", b"ubuntu-shim");
    put_esp(root, "EFI/ubuntu/grub.cfg", b"search --fs-uuid --set=root abcd");
}

fn entry(desc: &str, path: &str) -> BootEntry {
    BootEntry { id: format!("{{{desc}}}"), description: desc.into(), path: Some(path.into()) }
}

fn dual_ops(root: &Path) -> MockBootOps {
    let ops = MockBootOps::new(root, Some("ABCD-1234"));
    *ops.entries.borrow_mut() = vec![entry("Windows Boot Manager", r"\EFI\Microsoft\Boot\bootmgfw.efi"), entry("ubuntu", r"\EFI\ubuntu\shimx64.efi")];
    ops
}

fn fresh_ops(root: &Path) -> MockBootOps {
    let ops = MockBootOps::new(root, Some("1111-FFFF"));
    *ops.entries.borrow_mut() = vec![entry("Windows Boot Manager", r"\EFI\Microsoft\Boot\bootmgfw.efi")];
    ops
}

#[test]
fn boot_guard_recovery_runs_in_track_a_behind_bootops_and_never_touches_microsoft() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("bundle");
    fs::create_dir_all(dir.join("blobs")).unwrap();
    manifest::write(
        &dir,
        &BackupManifest {
            manifest_version: MANIFEST_VERSION_BUNDLE.into(),
            os: "Windows".into(),
            target_os: Some(OsTarget { family: "windows".into(), arch: "x86_64".into(), version: None }),
            ..Default::default()
        },
    )
    .unwrap();
    let (before, after) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    dual_boot_esp(before.path());
    boot_snapshot::take_snapshot(&dual_ops(before.path()), &dir, &never()).unwrap();
    put(after.path(), "EFI/Microsoft/Boot/bootmgfw.efi", b"windows-NEW");
    let ops = fresh_ops(after.path());

    let w = World::new();
    let o = PipelineOptions::new(dir.clone(), TargetEnv::windows());
    let mut events = Vec::new();
    let report = run(&o, &w.deps(Some(&ops)), &never(), &mut |e| events.push(e)).unwrap();

    let BootOutcome::Recovered(boot) = &report.boot else { panic!("{:?}", report.boot) };
    assert!(!boot.dry_run && boot.dirs.len() == 1 && boot.dirs[0].status == recover::DirStatus::Restored);
    let t = tree(after.path());
    assert_eq!(t["EFI/ubuntu/shimx64.efi"], b"ubuntu-shim");
    assert_eq!(t["EFI/Microsoft/Boot/bootmgfw.efi"], b"windows-NEW", "Windows' own folder is left alone");
    assert_eq!(ops.registered.borrow().len(), 1);
    assert!(boot.uuid.changed && boot.uuid.script_written);
    assert_eq!(ops.mounts.get(), ops.unmounts.get());
    assert!(events.iter().any(|e| e.track == Track::A && e.stage == Stage::BootGuard && e.state == ItemState::Done));
    assert_eq!(w.net.probes.get(), 0, "boot recovery is offline work");
    let alert = events.iter().find(|e| e.stage == Stage::BootGuard && e.state == ItemState::Done).and_then(|e| e.rescue.as_ref()).expect("rescue info on the boot event");
    assert_eq!((alert.old_uuid.as_deref(), alert.new_uuid.as_deref()), (Some("ABCD-1234"), Some("1111-FFFF")));
    assert!(alert.script_path.as_deref().is_some_and(|p| p.ends_with("fix_fstab_uuid.sh")));
    assert!(events.iter().filter(|e| e.rescue.is_some()).count() == 1, "only that one event carries it");

    // Without a BootOps (Linux until Phase B) and in a sandbox it is skipped, with a reason.
    let report = run(&o, &w.deps(None), &never(), &mut |_| {}).unwrap();
    assert!(matches!(&report.boot, BootOutcome::Skipped(why) if why.contains("no boot support")));
    let mut sandboxed = PipelineOptions::new(dir, TargetEnv::windows());
    sandboxed.sandbox_root = Some(tmp.path().join("sb"));
    let before_mounts = ops.mounts.get();
    let report = run(&sandboxed, &w.deps(Some(&ops)), &never(), &mut |_| {}).unwrap();
    assert!(matches!(&report.boot, BootOutcome::Skipped(why) if why.contains("sandbox")));
    assert_eq!(ops.mounts.get(), before_mounts);
}

#[test]
fn a_bundle_without_a_boot_snapshot_has_no_boot_step() {
    let fx = build(Spec::default());
    let report = run_with(&World::new(), &options(&fx, TargetEnv::windows())).0.unwrap();
    assert!(matches!(report.boot, BootOutcome::NotInBundle));
}

#[test]
fn cancelling_during_track_a_stops_the_pipeline() {
    let fx = build(Spec::default());
    let w = World::new();
    let cancel = AtomicBool::new(true);
    let err = run(&options(&fx, TargetEnv::windows()), &w.deps(None), &cancel, &mut |_| {}).unwrap_err();
    assert_eq!(err, PipelineError::Cancelled);
    assert!(!fx.sandbox.exists() && w.installs().is_empty());
}

// ---- 7. Telemetry ------------------------------------------------------------------------------

#[test]
fn telemetry_reports_throughput_eta_and_items_per_minute() {
    let clock = MockClock::default();
    let mut events = Vec::new();
    let mut emit = |e: TelemetryEvent| events.push(e);
    let mut tel = Tel::new(&mut emit, &clock);

    tel.begin(Track::A, Stage::Files, 4, 1000);
    clock.now.set(Duration::from_secs(2));
    tel.add_bytes(500); // 2 s since the stage began: 250 B/s, 500 B left -> 2 s
    tel.finish_item(ItemState::Done, "first", None);
    clock.now.set(Duration::from_secs(2) + Duration::from_millis(50));
    tel.add_bytes(100); // under 200 ms since the last progress event: not emitted
    drop(tel);

    assert_eq!(events.len(), 2, "progress events are throttled");
    let p = &events[0];
    assert_eq!((p.state, p.bytes_done, p.bytes_total), (ItemState::Progress, 500, 1000));
    assert_eq!(p.throughput_bps, Some(250.0));
    assert_eq!(p.eta_secs, Some(2));
    let done = &events[1];
    assert_eq!((done.done, done.total, done.item.as_deref()), (1, 4, Some("first")));
    assert_eq!(done.items_per_min, Some(30.0));
}

#[test]
fn telemetry_eta_falls_back_to_items_when_there_are_no_bytes() {
    let clock = MockClock::default();
    let mut events = Vec::new();
    let mut emit = |e: TelemetryEvent| events.push(e);
    let mut tel = Tel::new(&mut emit, &clock);
    tel.begin(Track::B, Stage::Packages, 5, 0);
    clock.now.set(Duration::from_secs(60));
    tel.finish_item(ItemState::Done, "a", None);
    tel.finish_item(ItemState::Skipped, "b", Some("no package"));
    drop(tel);
    let last = events.last().unwrap();
    assert_eq!((last.items_per_min, last.eta_secs), (Some(2.0), Some(90)));
    assert_eq!(last.state, ItemState::Skipped);
    assert_eq!(last.detail.as_deref(), Some("no package"));
    // Events serialize to one JSON line each.
    let json = serde_json::to_string(last).unwrap();
    assert!(json.contains("\"track\":\"b\"") && json.contains("\"state\":\"skipped\"") && !json.contains('\n'));
}

// ---- 8. Small helpers ---------------------------------------------------------------------------

#[test]
fn source_os_comes_from_the_manifest() {
    let mut m = BackupManifest { os: "Windows".into(), ..Default::default() };
    assert_eq!(source_os(&m), Ok(Os::Windows));
    m.target_os = Some(OsTarget { family: "linux".into(), arch: "x86_64".into(), version: None });
    assert_eq!(source_os(&m), Ok(Os::Linux));
    m.target_os = Some(OsTarget { family: "macos".into(), ..Default::default() });
    assert!(source_os(&m).unwrap_err().contains("unsupported"));
}

#[test]
fn old_profiles_are_guessed_for_manifests_without_user_profile() {
    assert_eq!(guess_windows_profile(r"C:\Users\Old\Documents\x").as_deref(), Some(r"C:\Users\Old"));
    assert_eq!(guess_windows_profile("D:/Users/Old/x").as_deref(), Some(r"D:\Users\Old"));
    assert_eq!(guess_windows_profile(r"D:\data"), None);
    assert_eq!(guess_windows_profile(r"C:\Program Files\x"), None);
}

#[test]
fn sandbox_placement_keeps_linux_paths_below_the_sandbox() {
    let sb = Path::new("sandbox");
    assert_eq!(place(Some(sb), "/home/bob/.ssh", Os::Linux), sb.join("home").join("bob").join(".ssh"));
    assert_eq!(place(None, "/home/bob", Os::Linux), PathBuf::from("/home/bob"));
}
