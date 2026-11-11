# Active Context & Current Sprint State

## Current Phase
- **Phase 4: Post-Format Restoration Engine & Standalone Execution**: complete, **awaiting final review / commit approval**.
- All four delivery phases in `projectbrief.md` are implemented.

## History
- Phase 1+2 committed as `285f0d0`; Phase 3 as `27edd44`.

## Completed (Phase 4)
### Backend
- `restore.rs`:
  - **Detection:** finds backups from the launch argument, next to the exe, or on any local drive's `PostFormatBackup\`.
  - **Verification** (`plan_restore`, writes nothing):
    - manifest version check
    - target resolution
    - full decode of every blob (zstd checksum, structure, entry paths, file/byte counts vs manifest)
    - existing-file counts
    - winget availability
  - **Restore** (`run_restore`): re-verifies, installs apps (one per winget id), then extracts. Dry run returns the plan as a report and changes nothing.
  - **Path rules:**
    - `config_path` is limited to `%APPDATA%` / `%LOCALAPPDATA%` / `%USERPROFILE%` and expanded for the current user.
    - Custom paths are remapped from the old to the new profile (`user_profile`, legacy `X:\Users\<name>` fallback).
    - System folders are refused, blob names are checked, and winget ids are validated.
    - A sandbox root is supported.
  - **Winget:** `Installer` trait, real `Winget` implementation. The command is `winget install --id <id> --exact --source winget --silent --accept-source-agreements --accept-package-agreements`, run without a console window. Exit codes are classified (installed / already installed / reboot required / not found / failed).
- `compressor.rs`: `verify_blob` (read-only full decode, counts existing targets) and `extract_blob` (overwrite or keep-existing, per-file temp + rename, cancellable).
- `manifest.rs`: new `user_profile` field. `backup.rs`: `copy_agent` places `PostFormatAgent.exe` in `<drive>\PostFormatBackup\` after each backup.
- `commands.rs`:
  - New: `detect_backups`, `verify_restore`, `start_restore`, `cancel_job`, and the `restore-progress` event.
  - The `JobState` job slot is now shared by backup and restore; `cancel_backup` became `cancel_job`.

### Frontend
- `restore.ts` + Restore tab:
  - backup list, or a pasted folder or manifest path
  - options: install apps, overwrite existing, sandbox folder
  - verify → plan with per-blob ✔/✖, targets and existing-file badges
  - an overwrite acknowledgement before any existing file is replaced
  - Dry run / Restore with progress and Cancel, plus a per-app and per-item report
- A "Backup found" banner on startup. A launch from a backup drive jumps straight to Restore.

### Verification
- `cargo check --all-targets`: clean, 0 warnings. `cargo test`: **33 passed** (4 host tests opt-in). `npm run build`: passes.
- Mock end-to-end (`mock_restore_into_sandbox_restores_everything_byte_for_byte`): a multi-path app, a single-file profile, a reinstall-only app, an unmapped app, and a custom folder recorded under a different old profile.
  - Restored byte-for-byte into the sandbox; each winget id installed exactly once.
  - Custom path remapped onto the current profile; nothing written outside the sandbox.
- Also covered:
  - dry run changes nothing and counts existing files
  - a corrupted blob blocks everything (no installs, no writes)
  - missing winget blocks unless installs are off
  - 5 kinds of tampered manifest are rejected
  - template, remap, sandbox, exit-code and launch-path rules
- Host:
  - `host_backup_restore_e2e`: a real backup to `D:\`, then a full restore into a sandbox. `.gitconfig`, the `obs-studio` profile (after exclusions) and `docs/` are byte-identical to the live sources, installs were deduped, and D: was cleaned up.
  - `host_winget_version`: winget v1.29.380.
- **Standalone:** release exe built (`--no-bundle`), **4.97 MB**. Run as `D:\PostFormatBackup\PostFormatAgent.exe` with no arguments, it auto-detected the backup next to it, opened Restore with it preselected, and used 31 MB working set.

## Known Issues / Environment
- **C: drive nearly full** (~0.7 GB free at one point; 6.5 GB after `cargo clean`). Rust builds now go to `D:\pfa-build-target` (`CARGO_TARGET_DIR`). Don't build into `src-tauri\target` on C:.
- Partial VS 18 Community still shadows the VS 2022 Build Tools; build from the VS 2022 x64 Native Tools prompt.
- Left on D: for the user to try: test backup `D:\PostFormatBackup\20261111-154522` + `PostFormatAgent.exe` (safe to delete), and the build dir `D:\pfa-build-target`.
- The Restore tab's verified-plan and report rendering was not visually checked in the running app (the logic is covered by tests); the auto-detect launch screen was checked.
- Winget installers can start their app (e.g. Discord) and lock config files; such items report "Failed" with guidance to re-run restore with installs off. Some installers may still show UAC prompts.
- The standalone exe needs WebView2 (built into Windows 11; Windows 10 may need the runtime).
- Known folders redirected differently on the new machine (e.g. OneDrive Desktop) are restored to the remapped classic path.

## Possible Next Steps
- Commit Phase 4 after review.
- Signed release build + NSIS/MSI installers (`npm run tauri build`).
- Optional: detect running apps before backup/restore, a native folder picker (`tauri-plugin-dialog`, needs approval), analysis caching for large drives, winget correlation for unmapped apps.
