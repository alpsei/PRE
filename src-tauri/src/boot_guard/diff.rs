//! Pure comparisons: what is missing or changed on the current ESP, and whether its UUID changed.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use super::uuid::normalize_fat_uuid;
use super::{BootSnapshot, is_microsoft_dir, valid_dir_name, valid_rel_path};
use crate::recovery::integrity;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirDiff {
    pub name: String,
    /// Files absent from the current ESP.
    pub missing: Vec<String>,
    /// Files present but with different content (overwritten, e.g. by a Windows bootloader install).
    pub different: Vec<String>,
    pub intact: usize,
}

impl DirDiff {
    pub fn is_intact(&self) -> bool {
        self.missing.is_empty() && self.different.is_empty()
    }
}

/// Compares each backed-up directory with `esp_root\EFI\<name>`. `\EFI\Microsoft` and invalid
/// names are never compared (nor restored): the caller reports them as protected.
pub fn diff_efi(snapshot: &BootSnapshot, esp_root: &Path, cancel: &AtomicBool) -> io::Result<Vec<DirDiff>> {
    let mut out = Vec::new();
    for dir in &snapshot.efi_dirs {
        if is_microsoft_dir(&dir.name) || !valid_dir_name(&dir.name) {
            continue;
        }
        let base = esp_root.join("EFI").join(&dir.name);
        let mut diff = DirDiff { name: dir.name.clone(), missing: vec![], different: vec![], intact: 0 };
        for file in dir.files.iter().filter(|f| valid_rel_path(&f.rel)) {
            let mut path = base.clone();
            path.extend(file.rel.split('/'));
            match fs::metadata(&path) {
                Err(_) => diff.missing.push(file.rel.clone()),
                Ok(m) if !m.is_file() || m.len() != file.size_bytes => diff.different.push(file.rel.clone()),
                Ok(_) => match integrity::hash_file(&path, cancel) {
                    Ok(hash) if hash.eq_ignore_ascii_case(&file.blake3) => diff.intact += 1,
                    Ok(_) => diff.different.push(file.rel.clone()),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                    Err(_) => diff.different.push(file.rel.clone()),
                },
            }
        }
        out.push(diff);
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UuidChange {
    Same,
    Changed { old: String, new: String },
    /// One side could not be read, so nothing can be said.
    Unknown,
}

/// Compares the ESP UUID from before and after the format (case-insensitive, any spelling).
pub fn diff_uuid(old: Option<&str>, new: Option<&str>) -> UuidChange {
    match (old.and_then(normalize_fat_uuid), new.and_then(normalize_fat_uuid)) {
        (Some(o), Some(n)) if o == n => UuidChange::Same,
        (Some(old), Some(new)) => UuidChange::Changed { old, new },
        _ => UuidChange::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_diff_is_case_and_format_insensitive() {
        assert_eq!(diff_uuid(Some("abcd-1234"), Some("ABCD1234")), UuidChange::Same);
        assert_eq!(
            diff_uuid(Some("abcd-1234"), Some("0x1111ffff")),
            UuidChange::Changed { old: "ABCD-1234".into(), new: "1111-FFFF".into() }
        );
        assert_eq!(diff_uuid(None, Some("1111-FFFF")), UuidChange::Unknown);
        assert_eq!(diff_uuid(Some("garbage"), Some("1111-FFFF")), UuidChange::Unknown);
    }
}
