//! Filesystem size analyzer feeding the UI tree view and failsafe checklist.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path};

use walkdir::WalkDir;

use crate::models::{DirectoryNode, RiskThresholds};

pub const RISK_THRESHOLDS: RiskThresholds = RiskThresholds {
    large_dir_bytes: 1 << 30, // 1 GiB
    large_dir_files: 5_000,
};

/// Folders directly under any drive root that Windows manages itself.
const ANY_DRIVE_SYSTEM_DIRS: &[&str] = &["$Recycle.Bin", "System Volume Information"];

/// Folders directly under the system drive root that a reinstall recreates.
const SYSTEM_DRIVE_DIRS: &[&str] = &[
    "Windows",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "Recovery",
    "PerfLogs",
    "$WinREAgent",
    "$Windows.~BT",
    "$Windows.~WS",
    "Config.Msi",
    "MSOCache",
];

/// The one walk used by both size analysis and packaging, so estimates match what gets written.
/// Directories whose name matches `excludes` (case-insensitive) are pruned at any depth;
/// symlinks and junctions are reported but never followed.
pub fn walk<'a>(
    root: &Path,
    excludes: &'a [String],
) -> impl Iterator<Item = walkdir::Result<walkdir::DirEntry>> + use<'a> {
    WalkDir::new(root)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .filter_entry(move |e| !(e.file_type().is_dir() && is_excluded(&e.file_name().to_string_lossy(), excludes)))
}

/// Regenerable folders that are never worth carrying through a reinstall. Applied to app profile
/// sources only: a user's own folders are never silently thinned (CLAUDE.md failsafe rule).
pub const GLOBAL_EXCLUDES: &[&str] = &["Cache", "Code Cache", "GPUCache", "node_modules", "Temp"];

/// `excludes` plus [`GLOBAL_EXCLUDES`], without duplicates (case-insensitive).
pub fn with_global_excludes<S: AsRef<str>>(excludes: &[S]) -> Vec<String> {
    let mut all: Vec<String> = excludes.iter().map(|s| s.as_ref().to_string()).collect();
    for global in GLOBAL_EXCLUDES {
        if !all.iter().any(|e| e.eq_ignore_ascii_case(global)) {
            all.push((*global).to_string());
        }
    }
    all
}

/// Total (bytes, files) below `path`, counted exactly like [`analyze_directory`] but with each
/// top-level subdirectory walked on its own rayon task. Used for backup sizing, where no tree is needed.
pub fn measure(path: &str, excludes: &[String]) -> Result<(u64, u64), String> {
    use rayon::prelude::*;

    let root = Path::new(path);
    let meta = fs::symlink_metadata(root).map_err(|e| format!("cannot read {path}: {e}"))?;
    if !meta.is_dir() {
        return Ok((meta.len(), 1));
    }
    let (mut bytes, mut files) = (0u64, 0u64);
    let mut subdirs = Vec::new();
    for entry in fs::read_dir(root).map_err(|e| format!("cannot read {path}: {e}"))?.flatten() {
        let Ok(file_type) = entry.file_type() else { continue };
        if file_type.is_dir() {
            if !is_excluded(&entry.file_name().to_string_lossy(), excludes) {
                subdirs.push(entry.path());
            }
        } else if file_type.is_file() {
            if let Ok(m) = entry.metadata() {
                bytes += m.len();
                files += 1;
            }
        }
    }
    let (sub_bytes, sub_files) = subdirs
        .par_iter()
        .map(|dir| {
            let (mut b, mut f) = (0u64, 0u64);
            for entry in walk(dir, excludes).flatten() {
                if entry.file_type().is_file() {
                    if let Ok(m) = entry.metadata() {
                        b += m.len();
                        f += 1;
                    }
                }
            }
            (b, f)
        })
        .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    Ok((bytes + sub_bytes, files + sub_files))
}

/// Walks `path` once (see [`walk`]) and returns its totals plus one node per immediate subdirectory.
pub fn analyze_directory(path: &str, excludes: &[String]) -> Result<DirectoryNode, String> {
    let root_path = Path::new(path);
    let meta = fs::symlink_metadata(root_path).map_err(|e| format!("cannot read {path}: {e}"))?;
    let mut root = new_node(root_path, meta.is_dir());
    if !meta.is_dir() {
        root.size_bytes = meta.len();
        root.file_count = 1;
        return Ok(root);
    }

    let mut children: HashMap<OsString, DirectoryNode> = HashMap::new();
    for item in walk(root_path, excludes) {
        let entry = match item {
            Ok(entry) => entry,
            Err(err) => {
                root.skipped_entries += 1;
                if let Some(child) = err.path().and_then(|p| top_level(root_path, p)).and_then(|k| children.get_mut(&k)) {
                    child.skipped_entries += 1;
                }
                continue;
            }
        };
        let file_type = entry.file_type();
        let Some(key) = top_level(root_path, entry.path()) else {
            continue;
        };

        if file_type.is_dir() {
            match entry.depth() {
                1 => {
                    root.has_subdirs = true;
                    children.insert(key, new_node(entry.path(), true));
                }
                2 => {
                    if let Some(child) = children.get_mut(&key) {
                        child.has_subdirs = true;
                    }
                }
                _ => {}
            }
        } else if file_type.is_file() {
            let size = match entry.metadata() {
                Ok(m) => m.len(),
                Err(_) => {
                    root.skipped_entries += 1;
                    continue;
                }
            };
            root.size_bytes += size;
            root.file_count += 1;
            if let Some(child) = children.get_mut(&key) {
                child.size_bytes += size;
                child.file_count += 1;
            }
        }
    }

    root.children = children.into_values().collect();
    root.children.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes).then_with(|| a.name.cmp(&b.name)));
    Ok(root)
}

fn is_excluded(dir_name: &str, excludes: &[String]) -> bool {
    excludes.iter().any(|ex| ex.eq_ignore_ascii_case(dir_name))
}

/// First path component of `path` below `root`.
fn top_level(root: &Path, path: &Path) -> Option<OsString> {
    match path.strip_prefix(root).ok()?.components().next()? {
        Component::Normal(name) => Some(name.to_os_string()),
        _ => None,
    }
}

fn is_system_managed(path: &Path) -> bool {
    let (Some(name), Some(parent)) = (path.file_name().and_then(|n| n.to_str()), path.parent()) else {
        return false;
    };
    if parent.parent().is_some() {
        return false; // only folders directly under a drive root
    }
    let listed = |dirs: &[&str]| dirs.iter().any(|d| d.eq_ignore_ascii_case(name));
    if listed(ANY_DRIVE_SYSTEM_DIRS) {
        return true;
    }
    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let on_system_drive = parent
        .to_string_lossy()
        .get(..system_drive.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(&system_drive));
    on_system_drive && listed(SYSTEM_DRIVE_DIRS)
}

fn new_node(path: &Path, is_dir: bool) -> DirectoryNode {
    DirectoryNode {
        system_managed: is_dir && is_system_managed(path),
        path: path.to_string_lossy().into_owned(),
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned()),
        is_dir,
        size_bytes: 0,
        file_count: 0,
        has_subdirs: false,
        skipped_entries: 0,
        children: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempTree(PathBuf);

    impl TempTree {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("pfa-analyzer-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            TempTree(dir)
        }

        fn file(&self, rel: &str, bytes: usize) {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, vec![0u8; bytes]).unwrap();
        }

        fn path(&self) -> &str {
            self.0.to_str().unwrap()
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn aggregates_totals_per_top_level_child() {
        let t = TempTree::new("totals");
        t.file("root.txt", 10);
        t.file("big/a.bin", 100);
        t.file("big/nested/b.bin", 200);
        t.file("small/c.txt", 5);

        let node = analyze_directory(t.path(), &[]).unwrap();
        assert_eq!(node.size_bytes, 315);
        assert_eq!(node.file_count, 4);
        assert!(node.has_subdirs);

        let names: Vec<_> = node.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["big", "small"]);
        assert_eq!(node.children[0].size_bytes, 300);
        assert_eq!(node.children[0].file_count, 2);
        assert!(node.children[0].has_subdirs);
        assert!(!node.children[1].has_subdirs);
    }

    #[test]
    fn excludes_match_directory_names_at_any_depth() {
        let t = TempTree::new("excludes");
        t.file("Default/Preferences", 50);
        t.file("Default/Cache/data_0", 1000);
        t.file("Default/Code Cache/js/x", 1000);

        let node = analyze_directory(t.path(), &["cache".into(), "Code Cache".into()]).unwrap();
        assert_eq!(node.size_bytes, 50);
        assert_eq!(node.file_count, 1);
    }

    #[test]
    fn parallel_measure_agrees_with_the_tree_analyzer() {
        let t = TempTree::new("measure");
        t.file("root.txt", 10);
        for i in 0..6 {
            t.file(&format!("d{i}/a.bin"), 100 + i);
            t.file(&format!("d{i}/deep/er/b.bin"), 7);
            t.file(&format!("d{i}/Cache/skip.bin"), 5000);
        }
        t.file("node_modules/x/y.js", 9000);
        let ex = with_global_excludes::<&str>(&[]);

        let tree = analyze_directory(t.path(), &ex).unwrap();
        assert_eq!(measure(t.path(), &ex).unwrap(), (tree.size_bytes, tree.file_count));
        assert_eq!(measure(t.path(), &ex).unwrap(), (10 + 6 * 7 + (100 * 6 + 15), 1 + 12));
        // Without the exclusions the skipped folders count.
        assert_eq!(measure(t.path(), &[]).unwrap().0, tree.size_bytes + 6 * 5000 + 9000);
    }

    #[test]
    fn global_excludes_are_added_once_and_keep_custom_ones() {
        let all = with_global_excludes(&["cache", "WorkspaceStorage"]);
        assert_eq!(all.iter().filter(|e| e.eq_ignore_ascii_case("cache")).count(), 1);
        for g in GLOBAL_EXCLUDES {
            assert!(all.iter().any(|e| e.eq_ignore_ascii_case(g)), "{g}");
        }
        assert!(all.contains(&"WorkspaceStorage".to_string()));
    }

    #[test]
    fn single_file_and_missing_paths() {
        let t = TempTree::new("file");
        t.file(".gitconfig", 42);
        let file = format!("{}\\.gitconfig", t.path());

        let node = analyze_directory(&file, &[]).unwrap();
        assert!(!node.is_dir);
        assert_eq!((node.size_bytes, node.file_count), (42, 1));

        assert!(analyze_directory(&format!("{}\\nope", t.path()), &[]).is_err());
    }

    #[test]
    fn only_os_folders_at_a_drive_root_are_system_managed() {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        assert!(is_system_managed(Path::new(&format!("{sys}\\Windows"))));
        assert!(is_system_managed(Path::new(&format!("{sys}\\program files"))));
        assert!(is_system_managed(Path::new("Z:\\$Recycle.Bin")));
        assert!(!is_system_managed(Path::new("Z:\\Windows")));
        assert!(!is_system_managed(Path::new(&format!("{sys}\\Users"))));
        assert!(!is_system_managed(Path::new(&format!("{sys}\\data\\Windows"))));
    }
}
