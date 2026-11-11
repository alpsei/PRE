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