# Active Context & Current Sprint State

## Current Phase
- **Phase 2: System Scanning Engine & AppData Mapping**: complete, **awaiting user review** before Phase 3.

## Completed
### Phase 1: Project Initialization (approved)
- Tauri v2 scaffold (Vite 8, TypeScript 6, Tailwind v4 via `@tailwindcss/vite`, Rust edition 2024), approved stack only.
- Local git repo initialized in the project root (branch `main`, nothing committed yet).
- Memory bank synced: `projectbrief.md` populated, `techContext.md` created (tech section moved out of `systemPatterns.md`).

### Phase 2: Scanning Engine
1. **Registry scanner** (`scanner/registry.rs`): reads `...\CurrentVersion\Uninstall` from HKLM 64-bit view, HKLM 32-bit view (WOW6432Node) and HKCU via `winreg`. Hides the same entries "Apps & features" hides (SystemComponent=1, ParentKeyName, patch ReleaseTypes); dedupes by name+version; sorted by name. Returns name, version, publisher, install location, estimated size, hive, registry key, winget id, profile paths.
2. **AppData path mapper** (`scanner/appdata_map.rs`): ordered rule dictionary (first match wins) on `DisplayName` (Exact/Prefix, case-insensitive). Covers VS Code (+Insiders), Brave, Chrome, Edge, Firefox, Discord, Slack, Telegram, Git, JetBrains (IntelliJ CE/Ultimate, PyCharm CE/Pro, WebStorm, Rider, CLion, GoLand), Notepad++, OBS Studio, PowerToys, VLC, 7-Zip (reinstall-only). Paths stored as portable `%APPDATA%` / `%LOCALAPPDATA%` / `%USERPROFILE%` templates. Shared exclusion lists for Chromium (Cache, Code Cache, GPUCache, CacheStorage, Dawn/Shader caches, Crashpad, ...) and Electron apps.
3. **Directory analyzer** (`analyzer.rs`): single `walkdir` pass, no symlink/junction following; returns root totals plus immediate subdirectories (size, file count, `has_subdirs` for lazy expansion, `skipped_entries`), largest first. Optional `excludes` (directory names, any depth). Accepts single files (e.g. `.gitconfig`).
4. IPC: `scan_installed_apps`, `analyze_directory(path, excludes?)` run on `spawn_blocking`. Frontend renders the app list and a basic folder-size list (`src/main.ts`).

### Verification
- `cargo check --all-targets`: clean, no warnings. `cargo test`: 8 passed.
- Host smoke test (`cargo test host_smoke -- --ignored --nocapture`): 123 apps, 8 mapped (7-Zip, Brave, Discord, Git, IntelliJ CE, Edge, VS Code, OBS), all profile paths exist; `%APPDATA%` = 11.2 GB / 104,027 files / 0 skipped.
- `npm run build`: passes.

## Known Issues / Environment
- **Toolchain conflict:** a partial `VS 18 Community` install has `link.exe` but no MSVC libs, and rustc picks it first, so builds fail with `LNK1104: cannot open file 'msvcrt.lib'`. Workaround: build from the *x64 Native Tools Command Prompt for VS 2022* (or `vcvars64.bat`). Fix: add the "Desktop development with C++" workload to VS 18 Community, or remove its partial MSVC component.
- Sizes are logical (`metadata.len()`); OneDrive cloud-only placeholders count at full size.
- Winget ids come only from the rule dictionary; unmapped apps get `winget_id: null`.

## Next Steps (Phase 3, pending approval)
- Selection UI: app checklist + lazy-expanding storage tree using `analyze_directory`.
- Failsafe rule (CLAUDE.md #4): define size / file-count thresholds and flag large unselected directories with yellow badges.
- Show payload estimate per profile path (`analyze_directory` with the path's `excludes`).
- Start `compressor.rs` (zstd streaming) and manifest generation.
- Optional: correlate unmapped apps with winget via `winget export` / `winget list`.
