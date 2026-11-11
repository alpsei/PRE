//! Filesystem size analyzer feeding the UI tree view and failsafe checklist.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path};

use walkdir::WalkDir;

use crate::models::DirectoryNode;

/// Walks `path` once and returns its totals plus one node per immediate subdirectory.
/// Directories whose name matches `excludes` (case-insensitive) are skipped at any depth.
/// Symlinks and junctions are not followed.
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
    let walker = WalkDir::new(root_path)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| !(e.file_type().is_dir() && is_excluded(&e.file_name().to_string_lossy(), excludes)));

    for item in walker {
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

fn new_node(path: &Path, is_dir: bool) -> DirectoryNode {
    DirectoryNode {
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
    fn single_file_and_missing_paths() {
        let t = TempTree::new("file");
        t.file(".gitconfig", 42);
        let file = format!("{}\\.gitconfig", t.path());

        let node = analyze_directory(&file, &[]).unwrap();
        assert!(!node.is_dir);
        assert_eq!((node.size_bytes, node.file_count), (42, 1));

        assert!(analyze_directory(&format!("{}\\nope", t.path()), &[]).is_err());
    }
}
