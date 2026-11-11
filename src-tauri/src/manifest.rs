//! `backup_manifest.json` schema and writer (see docs/memory-bank/systemPatterns.md).

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::models::SkippedFile;

pub const MANIFEST_FILE: &str = "backup_manifest.json";
pub const MANIFEST_VERSION: &str = "1.0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupManifest {
    pub manifest_version: String,
    pub created_at: String,
    pub os: String,
    /// `%USERPROFILE%` at backup time, used to remap custom paths onto a new profile.
    #[serde(default)]
    pub user_profile: Option<String>,
    pub apps: Vec<ManifestApp>,
    pub custom_paths: Vec<ManifestCustomPath>,
    #[serde(default)]
    pub skipped_files: Vec<SkippedFile>,
}

/// One entry per packaged profile path. An app with several profile paths appears once per path;
/// reinstall-only apps have `config_path`/`blob_file` set to `null`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestApp {
    /// Winget package id, e.g. `Microsoft.VisualStudioCode`; `null` if the app is not in the rule dictionary.
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    /// `%ENVVAR%`-relative path, e.g. `%APPDATA%\Code\User`.
    pub config_path: Option<String>,
    pub blob_file: Option<String>,
    #[serde(default)]
    pub excludes: Vec<String>,
    #[serde(flatten)]
    pub stats: BlobSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestCustomPath {
    pub original_path: String,
    pub blob_file: String,
    #[serde(flatten)]
    pub stats: BlobSummary,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BlobSummary {
    #[serde(default)]
    pub original_size_bytes: u64,
    #[serde(default)]
    pub compressed_size_bytes: u64,
    #[serde(default)]
    pub file_count: u64,
}

/// Writes the manifest via a temp file + rename, so a crash never leaves a half-written manifest.
pub fn write(dir: &Path, manifest: &BackupManifest) -> io::Result<PathBuf> {
    let json = serde_json::to_vec_pretty(manifest).map_err(io::Error::other)?;
    let tmp = dir.join(format!("{MANIFEST_FILE}.tmp"));
    let mut file = File::create(&tmp)?;
    file.write_all(&json)?;
    file.sync_all()?;
    drop(file);
    let path = dir.join(MANIFEST_FILE);
    fs::rename(&tmp, &path)?;
    Ok(path)
}

/// (`created_at` as ISO-8601 UTC, folder-safe `YYYYMMDD-HHMMSS` stamp).
pub fn timestamps(time: SystemTime) -> (String, String) {
    let secs = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (y, mo, d) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    let (h, mi, s) = (rem / 3600, rem % 3600 / 60, rem % 60);
    (
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z"),
        format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}"),
    )
}

/// Days since 1970-01-01 to (year, month, day). Howard Hinnant's `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn formats_utc_timestamps() {
        let at = |secs| timestamps(UNIX_EPOCH + Duration::from_secs(secs));
        assert_eq!(at(0).0, "1970-01-01T00:00:00Z");
        assert_eq!(at(1_700_000_000), ("2023-11-14T22:13:20Z".into(), "20231114-221320".into()));
        assert_eq!(at(951_782_400).0, "2000-02-29T00:00:00Z");
    }

    #[test]
    fn schema_keeps_documented_keys() {
        let manifest = BackupManifest {
            manifest_version: MANIFEST_VERSION.into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            os: "Windows".into(),
            user_profile: Some(r"C:\Users\x".into()),
            apps: vec![ManifestApp {
                id: Some("Microsoft.VisualStudioCode".into()),
                name: "VS Code".into(),
                version: None,
                config_path: Some(r"%APPDATA%\Code\User".into()),
                blob_file: Some("app_vscode.bin".into()),
                excludes: vec![],
                stats: BlobSummary { original_size_bytes: 10, compressed_size_bytes: 4, file_count: 1 },
            }],
            custom_paths: vec![ManifestCustomPath {
                original_path: r"C:\Users\x\Desktop\dataset".into(),
                blob_file: "data_dataset.bin".into(),
                stats: BlobSummary::default(),
            }],
            skipped_files: vec![],
        };
        let json = serde_json::to_value(&manifest).unwrap();
        assert_eq!(json["apps"][0]["id"], "Microsoft.VisualStudioCode");
        assert_eq!(json["apps"][0]["config_path"], r"%APPDATA%\Code\User");
        assert_eq!(json["apps"][0]["original_size_bytes"], 10);
        assert_eq!(json["custom_paths"][0]["blob_file"], "data_dataset.bin");

        let back: BackupManifest = serde_json::from_value(json).unwrap();
        assert_eq!(back.apps[0].stats.compressed_size_bytes, 4);
    }
}
