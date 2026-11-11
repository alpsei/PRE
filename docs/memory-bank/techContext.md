# Technical Context & Environment

## Target Platform
- **OS:** Windows 10 / 11 (x64)
- **WebView:** Microsoft Edge WebView2 (preinstalled on Windows 11)
- **Package Manager Integration:** Winget (`winget.exe`)

## Toolchain
- Rust stable, `x86_64-pc-windows-msvc` (installed via `rustup`), edition 2024
- Visual Studio 2022 Build Tools, workload "Desktop development with C++" (MSVC linker + Windows SDK)
  - Dev machine note: a partial VS 18 Community install shadows it (`LNK1104 msvcrt.lib`). Build from the VS 2022 x64 Native Tools prompt until that install is fixed.
- Node.js + npm; Vite 8, TypeScript 6, Tailwind CSS v4

## Approved Dependencies
### Rust crates
- `tauri` (v2), `tauri-build` (v2)
- `zstd` (high-performance binary compression; `zstdmt` feature for multithreaded encoding)
- `winreg` (Windows Registry scanning for installed software; Windows-only target dependency)
- `serde` / `serde_json` (manifest validation and IPC payload handling)
- `walkdir` (filesystem scanning and directory metrics)

### npm packages
- `@tauri-apps/api`, `@tauri-apps/cli` (v2)
- `vite`, `typescript`
- `tailwindcss`, `@tailwindcss/vite` (v4; approved by the user, see ADL-0004)

Anything else needs explicit user approval (CLAUDE.md rule 3).

## Project Structure
```
index.html, vite.config.ts, tsconfig.json, package.json
src/                    # UI only, no OS access
  main.ts               # tab shell + init
  apps.ts               # Applications & Profiles tab (app toggles, profile paths, exclusions)
  storage.ts            # User Data & Storage Tree tab (lazy tree, selection, failsafe risk math)
  backup.ts             # Backup Destination tab (drive pick, plan review, ack, progress)
  dom.ts                # DOM helpers, byte formatting, risk badge
  ipc.ts                # typed invoke()/listen() wrappers
  types.ts              # mirrors src-tauri/src/models.rs
  styles.css            # Tailwind entry
src-tauri/
  Cargo.toml, tauri.conf.json, capabilities/default.json
  src/
    main.rs, lib.rs     # entry + command registration
    commands.rs         # thin IPC handlers
    models.rs           # IPC payload types
    scanner/            # registry.rs (HKLM/HKCU uninstall), appdata_map.rs (rule dictionary)
    analyzer.rs         # shared walkdir walk, size/file-count metrics, risk thresholds
    storage.rs          # user shell folders (registry), drives + free space (kernel32 FFI)
    backup.rs           # plan validation + packaging orchestration, progress events
    compressor.rs       # PFAB zstd blob writer/extractor
    manifest.rs         # backup_manifest.json schema, atomic writer, UTC timestamps
```

## Testing
- `cargo test`: unit tests (rules, analyzer, blob round trip/corruption/traversal, plan validation, manifest).
- `cargo test host_smoke -- --ignored --nocapture`: real registry/AppData/drive scan.
- `PFA_E2E_TARGET=D:\ cargo test host_backup_e2e -- --ignored --nocapture`: real backup to a drive, verified by extraction, then removed.

## Commands
- `npm run tauri dev`: run the app with hot reload
- `npm run build`: type-check + build the frontend
- `cargo check` / `cargo test` (in `src-tauri/`): backend checks
- `npm run tauri build`: NSIS + MSI installers
