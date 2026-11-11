//! `backup_manifest.json` schema (see docs/memory-bank/systemPatterns.md).

#![allow(dead_code)] // wired up in the backup/restore phases

use serde::{Deserialize, Serialize};

pub const MANIFEST_VERSION: &str = "1.0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupManifest {
    pub manifest_version: String,
    pub created_at: String,
    pub os: String,
    pub apps: Vec<ManifestApp>,
    pub custom_paths: Vec<ManifestCustomPath>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestApp {
    /// Winget package id, e.g. `Microsoft.VisualStudioCode`.
    pub id: String,
    pub name: String,
    pub config_path: String,
    pub blob_file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestCustomPath {
    pub original_path: String,
    pub blob_file: String,
}
