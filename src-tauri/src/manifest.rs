//! `backup_manifest.json` schema and writer (see docs/memory-bank/systemPatterns.md).

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::migrate::packages::Pm;
use crate::models::SkippedFile;
use crate::pkgsource::{Direct, InstallSource, InstallSpec};

pub const MANIFEST_FILE: &str = "backup_manifest.json";
/// Written when every blob is a single file (readable by any agent).
pub const MANIFEST_VERSION: &str = "1.0";
/// Written when at least one blob is split into `.partN` files (FAT32 targets, ADL-0009).
/// An agent that only knows 1.0 refuses it instead of failing on a missing `.bin` file.
pub const MANIFEST_VERSION_SPLIT: &str = "1.1";
/// `\PRE_RECOVERY\` bundles: blake3 per blob part, bundled agent, OS target metadata.
pub const MANIFEST_VERSION_BUNDLE: &str = "2.0";
pub const SUPPORTED_VERSIONS: &[&str] = &[MANIFEST_VERSION, MANIFEST_VERSION_SPLIT, MANIFEST_VERSION_BUNDLE];
/// Manifest file name inside a `\PRE_RECOVERY\` bundle (legacy backups use [`MANIFEST_FILE`]).
pub const BUNDLE_MANIFEST_FILE: &str = "manifest.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BackupManifest {
    pub manifest_version: String,
    pub created_at: String,
    pub os: String,
    /// `%USERPROFILE%` at backup time, used to remap custom paths onto a new profile.
    #[serde(default)]
    pub user_profile: Option<String>,
    /// Machine the bundle was made on (2.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_os: Option<OsTarget>,
    /// The portable agent copied into the bundle (2.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentEntry>,
    pub apps: Vec<ManifestApp>,
    pub custom_paths: Vec<ManifestCustomPath>,
    #[serde(default)]
    pub skipped_files: Vec<SkippedFile>,
    /// HKCU registry values to put back (Windows to Windows only; see `registry.rs`). 2.0.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub registry: Vec<crate::registry::RegistryEntry>,
    /// VS Code extension ids (`publisher.name`), installed through the editor on the new machine
    /// instead of copying native extension folders. 2.0.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vscode_extensions: Vec<String>,
}

/// OS the bundle was created on, so a restore can tell same-OS from cross-OS.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsTarget {
    /// `windows` or `linux` (`std::env::consts::OS`).
    pub family: String,
    pub arch: String,
    /// Product name and build, e.g. `Windows 11 Home 10.0.26300`; `None` if it could not be read.
    #[serde(default)]
    pub version: Option<String>,
}

/// The agent binary stored next to the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEntry {
    pub file: String,
    pub size_bytes: u64,
    pub blake3: String,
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
    /// Fallback install sources (ADL-0015); absent in older manifests.
    #[serde(flatten)]
    pub source: AppSource,
}

/// How an app is reinstalled when winget is not enough. Every field is optional, so manifests
/// without them (all earlier versions) read exactly as before.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSource {
    /// The source chosen at backup time (the tag shown in the scan list).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_source: Option<InstallSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scoop_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choco_id: Option<String>,
    /// `https://` link to a `.exe` / `.msi` installer, tried after the package managers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_url: Option<String>,
    /// Silent switches for `direct_url`, e.g. `/S` or `/VERYSILENT /NORESTART`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_args: Option<String>,
    /// Linux: the package manager that owns the app and the id it installs by (ADL-0016).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pm: Option<Pm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pm_id: Option<String>,
    /// A portable app: this folder is packed in the bundle (as a custom path) and nothing is installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portable_path: Option<String>,
}

impl ManifestApp {
    /// The install chain this entry describes.
    pub fn spec(&self) -> InstallSpec {
        InstallSpec {
            winget: self.id.clone(),
            scoop: self.source.scoop_id.clone(),
            choco: self.source.choco_id.clone(),
            direct: self.source.direct_url.clone().map(|url| Direct { url, silent_args: self.source.silent_args.clone() }),
        }
    }

    /// The Linux package this entry reinstalls, when it has one.
    pub fn native_package(&self) -> Option<(Pm, &str)> {
        Some((self.source.pm?, self.source.pm_id.as_deref()?))
    }

    pub fn is_portable(&self) -> bool {
        self.source.install_source == Some(InstallSource::Portable) && self.source.portable_path.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestCustomPath {
    pub original_path: String,
    pub blob_file: String,
    #[serde(flatten)]
    pub stats: BlobSummary,
}

/// One `<blob_file>.partN` file of a split blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobPart {
    pub file: String,
    /// Checked before extraction, so a truncated copy to the USB stick is caught up front.
    pub size_bytes: u64,
    /// blake3 (hex) of this part; absent in 1.x manifests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BlobSummary {
    /// blake3 (hex) of a single-file blob (`blob_parts` empty); absent in 1.x manifests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
    #[serde(default)]
    pub original_size_bytes: u64,
    #[serde(default)]
    pub compressed_size_bytes: u64,
    #[serde(default)]
    pub file_count: u64,
    /// Empty: the blob is the single file `blob_file`. Otherwise the blob is these files,
    /// in order, `<blob_file>.part1`, `.part2`, ... (`blob_file` itself does not exist).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blob_parts: Vec<BlobPart>,
}

impl BackupManifest {
    pub fn uses_split_blobs(&self) -> bool {
        let stats = self.apps.iter().map(|a| &a.stats).chain(self.custom_paths.iter().map(|c| &c.stats));
        stats.into_iter().any(|s| !s.blob_parts.is_empty())
    }

    /// Lowest manifest version that can describe this backup.
    pub fn required_version(&self) -> &'static str {
        if self.uses_split_blobs() { MANIFEST_VERSION_SPLIT } else { MANIFEST_VERSION }
    }
}

/// Writes the manifest via a temp file + rename, so a crash never leaves a half-written manifest.
pub fn write(dir: &Path, manifest: &BackupManifest) -> io::Result<PathBuf> {
    let json = serde_json::to_vec_pretty(manifest).map_err(io::Error::other)?;
    // Bundles (2.0) use `manifest.json`; 1.x keeps the legacy name so old agents still find it.
    let name = if manifest.manifest_version == MANIFEST_VERSION_BUNDLE { BUNDLE_MANIFEST_FILE } else { MANIFEST_FILE };
    let tmp = dir.join(format!("{name}.tmp"));
    let mut file = File::create(&tmp)?;
    file.write_all(&json)?;
    file.sync_all()?;
    drop(file);
    let path = dir.join(name);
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
                source: AppSource::default(),
                id: Some("Microsoft.VisualStudioCode".into()),
                name: "VS Code".into(),
                version: None,
                config_path: Some(r"%APPDATA%\Code\User".into()),
                blob_file: Some("app_vscode.bin".into()),
                excludes: vec![],
                stats: BlobSummary { original_size_bytes: 10, compressed_size_bytes: 4, file_count: 1, ..Default::default() },
            }],
            custom_paths: vec![ManifestCustomPath {
                original_path: r"C:\Users\x\Desktop\dataset".into(),
                blob_file: "data_dataset.bin".into(),
                stats: BlobSummary::default(),
            }],
            skipped_files: vec![],
            ..Default::default()
        };
        let json = serde_json::to_value(&manifest).unwrap();
        assert_eq!(json["apps"][0]["id"], "Microsoft.VisualStudioCode");
        assert_eq!(json["apps"][0]["config_path"], r"%APPDATA%\Code\User");
        assert_eq!(json["apps"][0]["original_size_bytes"], 10);
        assert_eq!(json["custom_paths"][0]["blob_file"], "data_dataset.bin");

        // Single-file blobs keep the exact 1.0 shape: no `blob_parts` key at all.
        assert!(json["apps"][0].get("blob_parts").is_none());
        assert_eq!(manifest.required_version(), MANIFEST_VERSION);

        let back: BackupManifest = serde_json::from_value(json).unwrap();
        assert_eq!(back.apps[0].stats.compressed_size_bytes, 4);
    }

    #[test]
    fn split_blobs_are_described_and_bump_the_version() {
        let mut m = BackupManifest {
            manifest_version: MANIFEST_VERSION.into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            os: "Windows".into(),
            user_profile: None,
            apps: vec![],
            custom_paths: vec![ManifestCustomPath {
                original_path: r"C:\data".into(),
                blob_file: "data_data.bin".into(),
                stats: BlobSummary {
                    compressed_size_bytes: 3,
                    blob_parts: vec![
                        BlobPart { file: "data_data.bin.part1".into(), size_bytes: 2, blake3: None },
                        BlobPart { file: "data_data.bin.part2".into(), size_bytes: 1, blake3: None },
                    ],
                    ..Default::default()
                },
            }],
            skipped_files: vec![],
            ..Default::default()
        };
        assert!(m.uses_split_blobs());
        assert_eq!(m.required_version(), MANIFEST_VERSION_SPLIT);

        let json = serde_json::to_value(&m).unwrap();
        assert_eq!(json["custom_paths"][0]["blob_parts"][1]["file"], "data_data.bin.part2");
        assert_eq!(json["custom_paths"][0]["blob_parts"][0]["size_bytes"], 2);

        // A 1.0 manifest (no `blob_parts` key) still loads, as a single-file blob.
        m.custom_paths[0].stats.blob_parts.clear();
        let old = serde_json::to_string(&m).unwrap();
        assert!(!old.contains("blob_parts"));
        let back: BackupManifest = serde_json::from_str(&old).unwrap();
        assert!(back.custom_paths[0].stats.blob_parts.is_empty());
        assert!(!back.uses_split_blobs());
    }

    #[test]
    fn install_sources_are_optional_and_round_trip() {
        // A manifest written before ADL-0015 has none of the fields and reads as "winget id or manual".
        let old = r#"{"id":"Git.Git","name":"Git","version":null,"config_path":null,"blob_file":null}"#;
        let app: ManifestApp = serde_json::from_str(old).unwrap();
        assert_eq!(app.source, AppSource::default());
        assert_eq!(app.spec().primary(), InstallSource::Winget);
        let text = serde_json::to_string(&app).unwrap();
        assert!(!text.contains("scoop_id") && !text.contains("install_source"), "{text}");

        let new = r#"{"id":null,"name":"Tool","config_path":null,"blob_file":null,"install_source":"scoop","scoop_id":"extras/tool","direct_url":"https://a.example/t.exe","silent_args":"/S"}"#;
        let app: ManifestApp = serde_json::from_str(new).unwrap();
        assert_eq!(app.spec().steps(), [(crate::migrate::packages::Pm::Scoop, "extras/tool".to_string())]);
        assert_eq!(app.spec().direct.unwrap().silent_args.as_deref(), Some("/S"));
        let portable = ManifestApp { source: AppSource { install_source: Some(InstallSource::Portable), portable_path: Some("D:\\T".into()), ..Default::default() }, ..app };
        assert!(portable.is_portable());
    }
}
