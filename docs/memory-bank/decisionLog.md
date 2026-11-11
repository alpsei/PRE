# Architecture Decision Log

## [ADL-0001] Choice of Framework: Tauri v2
- **Decision:** Selected Tauri v2 over Electron and Avalonia.
- **Rationale:** Achieves minimal installer size (~3-5 MB), sub-50MB RAM usage, native Windows WebView2 integration, and ultra-fast Rust-based file/compression operations.

## [ADL-0002] Compression Engine: Zstandard (`zstd`)
- **Decision:** Use `zstd` for binary blob packaging.
- **Rationale:** Delivers extremely high decompression speeds needed during post-format restoration while maintaining excellent compression ratios for AppData files.

## [ADL-0003] Dual-Layer Data Risk Mitigation
- **Decision:** Hybrid approach combining rule-based AppData mapping with GUI directory tree scanning and unselected size warnings.
- **Rationale:** Completely eliminates the risk of AI hallucination or missed user data (datasets, photos, personal files).

## [ADL-0004] Phase 1 Scaffold Conventions
- **Decision:** Tailwind CSS v4 integrated via the official `@tailwindcss/vite` plugin (no PostCSS config). Dropped `tauri-plugin-opener` from the template. IPC payloads use snake_case field names, matching the `backup_manifest.json` schema; `src/types.ts` mirrors `models.rs` by hand. `winreg` is a Windows-only target dependency.
- **Rationale:** Keeps dependencies inside the approved stack, uses one naming convention end to end, and leaves the crate buildable off Windows for CI or tooling.

## [ADL-0005] Scanning Engine Rules
- **Decision:** Winget ids and profile paths come from a static, ordered rule dictionary matched on registry `DisplayName` (Exact/Prefix, case-insensitive, first match wins), not from calling `winget` at scan time. Profile paths are stored as `%ENVVAR%\relative` templates. Exclusions are directory names matched case-insensitively at any depth. The analyzer does not follow symlinks/junctions and reports logical file sizes.
- **Rationale:** Deterministic, offline and fast (no winget process or network), in line with ADL-0003. Env-var templates keep the manifest portable across user names and drive letters. Name-based exclusions work across browser profiles (`Default`, `Profile 1`, ...). Not following junctions avoids loops such as `LOCALAPPDATA\Application Data`.

## [ADL-0006] Backup Packaging & Safety Rules
- **Decision:**
  - Blobs use a minimal custom container ("PFAB v1", see `systemPatterns.md`) inside a single checksummed zstd frame, instead of tar/zip. Multithreading comes from zstd's own `zstdmt` feature.
  - Drive enumeration and free space use `kernel32` FFI declared in-crate. Known folders come from the `User Shell Folders` registry key (honors OneDrive redirection).
  - The plan is validated in Rust and re-validated at start. It blocks on:
    - the system drive as destination
    - a source that contains the destination
    - missing sources
    - free space below the uncompressed size plus 256 MiB
  - Nested or duplicate sources are dropped, and apps whose profile ends up covered elsewhere become reinstall-only.
  - Locked or unreadable files are skipped and listed (`skipped_files`) rather than failing the backup.
  - On error or cancel, only the timestamped folder created by that run is removed.
  - The manifest keeps the original keys and adds `version`, `excludes`, size stats and `skipped_files`. `config_path` and `blob_file` may be `null` (reinstall-only apps).
- **Rationale:** No new crates. The checksum detects corrupted blobs at restore time. The system-drive and failsafe checks protect against the main ways to lose data: writing the backup onto the disk being formatted, or leaving large folders behind. Partial or locked files never silently corrupt a blob.