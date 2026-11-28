//! Cross-OS migration (Windows <-> Linux): package mapping, config path resolution and the
//! VS Code extension list. Pure logic with no machine access; the restore pipeline (Step 5) feeds
//! it manifest data and applies the results.

pub mod extensions;
pub mod packages;
pub mod paths;
