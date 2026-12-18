output_language: tr

# PRE (Post-format Recovery Engine)

Tauri v2 app (Rust backend in `src-tauri/`, TypeScript UI in `src/`). Backs up app configs and user data
to `<drive>\PRE_RECOVERY\` and restores them after a Windows (or Linux) reinstall.
Full detail: `docs/memory-bank/` (activeContext, systemPatterns, decisionLog ADL-0001..0014).

## Frontend (`src/`, TypeScript, no framework)
A four-step wizard: Scan and select, Safety check, Build the bundle, Restore (`wizard.ts`, `step1`-`step4`, `gauge.ts`, `state.ts`).
`npm run preview:mock` shows it with sample data in a browser (`mock.ts`, preview build only). Never run `tauri dev` here.

## Main Rust modules (`src-tauri/src/`)
- `backup.rs` build plan, stage bundle (blobs, boot snapshot, answer files), verify, atomic commit
- `agent/` local assistant: `config` (settings file), `endpoint` (loopback rule), `http` (plain HTTP/1.1 over TcpStream), `llm` (OpenAI chat + tool calls, `LlmClient` trait), `tools` (six read-only tools), `runner` (6-step loop); UI in `src/agent.ts`
- `platform/` OS split (`Platform` trait; `windows.rs`, `linux.rs` chosen by cfg); `linux_scan.rs` package and settings scan parsers; `linux_storage.rs` mounts and free space
- `safety_guard.rs` refuses boot, mount and kernel paths (after `..` and symlinks); `cmdline.rs` `PRE scan|backup|restore`
- `pkgsource.rs` install fallback chain (winget, scoop, chocolatey, direct download), source tags, id/URL validation, manual list
- `restore.rs` GUI restore (verify, winget, extract); `Installer` trait
- `pipeline.rs` headless restore: blake3 gate -> plan -> Track A (files, registry, boot guard) -> Track B (3 s network poller, installs, VS Code extensions)
- `cli.rs` `--auto-restore [--bundle] [--target-user] [--dry-run] [--headless|--window]`; Windows opens the window, Linux stays headless
- `preview.rs` read-only wizard previews; `unattend/safety.rs` checks generated answer files
- `host.rs` real machine bindings (never run in tests); `registry.rs` HKCU restore via `RegistryOps`
- `compressor.rs` zstd blobs, split parts, entry filter; `recovery/` bundle + blake3
- `boot_guard/` dual-boot EFI snapshot/recovery (`BootOps`); `migrate/` cross-OS rules; `unattend/` answer files

## How it works
Backup -> `PRE_RECOVERY.partial` -> re-read + blake3 -> rename to `PRE_RECOVERY`.
Restore (auto) -> gate verifies every chunk before any write -> offline work -> waits for network -> installs.

## Safety rules
Never run the binary or touch host registry/EFI/winget in development; tests use mocks and tempfile only.
New crates need user approval.
