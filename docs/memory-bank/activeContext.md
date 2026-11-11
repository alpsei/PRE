# Active Context & Current Sprint State

## Current Phase
- **Phase 4: Post-Format Restoration Engine & Standalone Execution**: complete, **awaiting final review / commit approval**.
- All four delivery phases in `projectbrief.md` are implemented.

## History
- Phase 1+2 committed as `285f0d0`; Phase 3 as `27edd44`.

## Feature: FAT32 destinations via split blobs (after Phase 4)
- **Why:** FAT32 USB sticks cannot hold a file of 4 GiB or more, and the user does not want to reformat them.
- **What:**
  - `compressor.rs`: `SplitWriter` cuts the compressed stream every `PART_SIZE` = 2 GiB into `<blob>.part1`, `.part2`, ... A blob that fits in one part stays a plain `.bin`. `PartsReader` chains the parts for verify and extract. `write_blob` takes a part size and removes its parts on failure or cancel. `verify_blob` / `extract_blob` now take the list of part paths (`part_paths`).
  - `manifest.rs`: `BlobSummary.blob_parts` (`BlobPart { file, size_bytes }`), written only for split blobs. Manifest version `1.1` when any blob is split, else `1.0`; both are accepted on read.
  - `restore.rs`: validates part names and checks that each part exists with the recorded size before decoding (a partial copy is reported by file name); chains parts for verify and extract.
  - Drive check: reads the file system name, runs a bounded test write on the destination (`storage::check_writable`), and adds a note for FAT-family volumes. File system type never affects readiness. `PROBE_TIMEOUT` raised 4 s → 10 s so slow-to-wake USB drives are not flagged.
  - UI: drives show their file system and a FAT32 note; the restore plan shows part counts.
- **Verification:**
  - `cargo check --all-targets` clean; `cargo test`: 56 passed. New tests cover:
    - split boundaries (exact multiples, off-by-one, empty)
    - a multi-part round trip byte for byte
    - missing, truncated, swapped and dropped parts
    - cleanup after a write fails after two parts, and after a cancel
    - manifest 1.0 vs 1.1 and unknown versions
    - tampered part names
    - a backup and full restore through manifest 1.1
    - FAT32/exFAT/NTFS all ready, the write check, and a drive that never answers
  - Real drive: backup to `D:\` with `PFA_E2E_PART_SIZE=16384` produced `app_obs_studio.bin.part1/.part2` plus plain `.bin` files and a `1.1` manifest; the restore was identical to the live sources, and the test cleaned up after itself.
  - Backward compatibility: the old `1.0` backup made earlier (`D:\PostFormatBackup\20261111-154522`) verifies completely with the new code (`host_verify_backup`).
- **Not tested:** a real FAT32 volume. This machine has no FAT32 drive, and creating one needs admin rights, so the 4 GiB limit itself was not hit on real hardware. The split logic is covered by tests with small part sizes. Please try a FAT32 stick with a backup larger than 4 GB.
- FAT16/FAT12 volumes (2 GiB file limit) are noted as FAT but a 2 GiB part is 1 byte over their limit; these are very rare and not handled.
- Not yet committed.

## Hotfix: UI freeze with USB drives (after Phase 4)
- **Symptom:** the window froze after pressing Refresh, and kept freezing at launch. Windows logged `Application Hang` (event 1002) for `PostFormatAgent.exe`, which means the Rust main thread was blocked, not the page's JS.
- **Cause:** `list_drives` and `list_user_folders` were plain `fn` commands, which Tauri runs **on the main thread**. `list_drives` calls `GetDiskFreeSpaceExW` / `GetVolumeInformationW` on every drive, and a USB drive that is busy, not ready or half-removed can block those for a long time. The frontend calls it at startup and on Refresh, so the freeze repeated on every launch while the drive was attached. (Folder scans were already on `spawn_blocking`; they were not the cause.)
- **Also found:** removable drives were enumerated, but a drive whose size query failed was silently dropped (`?`), so a not-ready USB "disappeared".
- **Fix:**
  - Both commands are now `async` + `run_blocking`.
  - `storage::run_bounded` runs each drive probe (and each shell-folder `is_dir`) on its own thread with a 4 s deadline. A stuck thread is abandoned, never awaited.
  - Drives that fail or time out are listed with `ready: false` and a note (`DriveKind::Unknown` if the type could not be read). They are disabled in the UI, rejected by `build_plan`, and skipped by `detect_backups` and the storage tree.
  - `SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX)` at startup, so Windows can't block on "no disk in the drive" dialogs.
  - `detect_backups` searches each drive on a bounded thread.
  - Frontend: Refresh is disabled while running and shows errors; each tab initializes independently (`Promise.allSettled`) and shows an error banner instead of leaving a half-loaded UI.
- **Verification:**
  - `cargo check --all-targets` clean; `cargo test`: 36 passed, including a simulated drive that hangs for 30 s (list returns in well under 1 s, other drives intact) and a probe that panics.
  - `npm run build` passes.
  - `npm run tauri dev`: launches clean. 20 rapid Refresh clicks, then a full walk of C: (~1.6M files, still running after 20 s), with 0 of 126 samples reported as not responding. The tab bar stayed usable throughout.
- **Not reproduced:** no USB drive was attached during testing, so the real stuck-drive case was only simulated. Please retest with the USB that froze it.
- Nothing is persisted by the frontend (no localStorage), so there was no saved state to reset at startup.
- Not yet committed.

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
