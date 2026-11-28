//! `\PRE_RECOVERY\` bundle: a self-contained folder on the target drive holding the portable agent,
//! `manifest.json` and the zstd blobs, each with a blake3 checksum.

pub mod bundle;
pub mod integrity;
