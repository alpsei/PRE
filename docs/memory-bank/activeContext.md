# Active Context & Current Sprint State

## Current Phase
- **Phase 3: Selection UI, Risk Warnings & Compression Engine**: complete, **awaiting user approval** before Phase 4.

## History
- Phase 1 (scaffold) and Phase 2 (registry scanner, AppData map, analyzer) approved; committed as `285f0d0`.

## Completed (Phase 3)
### Frontend (`src/`)
- **Applications & Profiles** (`apps.ts`): every detected app has a toggle. Recognized apps with a profile on disk start selected; everything else is opt-in. Each profile path shows its template, size after exclusions and an expandable exclusion list. Filter box plus "Select recognized" / "Select none" buttons. Unmapped apps can still be selected and are recorded for manual reinstall.
- **User Data & Storage Tree** (`storage.ts`):
  - Desktop, Documents, Downloads, Pictures, Videos and Music are read from the registry (honors OneDrive redirection) and measured on load.
  - Custom folders can be added by path. Drives are analyzed when expanded. The tree loads subfolders on expand.
  - Selecting a folder covers its subtree; covered children show as checked and disabled.
- **Failsafe** (CLAUDE.md #4):
  - Folders whose unselected data is ≥ 1 GiB or ≥ 5,000 files get yellow badges, and a banner lists the top-most ones.
  - OS-owned folders (`C:\Windows`, `Program Files`, ...) are exempt.
  - The Backup tab repeats the list and blocks Start until the user ticks an acknowledgement, which resets if the list changes.
- **Backup Destination** (`backup.ts`):
  - Drive list with free/total space; the system drive is disabled.
  - "Review plan" shows sources, sizes, required vs free space, problems and notes. Any selection change makes the plan stale and requires a new review.
  - Live progress bar, Cancel, and a result summary listing skipped/locked files.

### Backend (`src-tauri/src/`)
- `storage.rs`: user shell folders (registry); drives, labels and free space via `kernel32` FFI.
- `compressor.rs`: PFAB v1 blob writer/extractor. zstd level 3, multithreaded (`zstdmt` feature), content checksum. Locked files are skipped and recorded; shrinking files are zero-padded and recorded. Cancel is checked per 1 MiB chunk. Extraction is protected against path traversal.
- `manifest.rs`: schema (original keys plus version/excludes/stats/skipped_files), atomic write, UTC timestamps.
- `backup.rs`:
  - Plan validation blocks on:
    - the system drive as destination
    - a source containing the destination
    - missing sources
    - space < uncompressed size + 256 MiB
    - an empty selection
  - Nested or duplicate sources are dropped; covered apps become reinstall-only.
  - Run: re-validates, writes `<drive>\PostFormatBackup\<YYYYMMDD-HHMMSS>\*.bin` + `backup_manifest.json`, emits `backup-progress`, and on error or cancel removes only its own folder.
- New IPC: `get_risk_thresholds`, `list_user_folders`, `list_drives`, `plan_backup`, `start_backup`, `cancel_backup`.

### Verification
- `cargo check --all-targets`: clean, no warnings. `cargo test`: 22 passed (2 host tests ignored by default).
- `host_backup_e2e` against `D:\`: Git `.gitconfig`, OBS profile (excludes applied), an unmapped app and `docs/` were packaged: 3 blobs, 25 files, 140,856 → 24,116 bytes. Manifest valid. Every blob extracted with matching file counts and byte totals; `.gitconfig` is byte-identical. Test output was deleted from D: afterwards.
- `npm run build`: passes (strict TS). `npm run tauri dev` launched; the UI loads real folders and drives, risk badges show, and system folders are exempt.

## Known Issues / Environment
- Partial VS 18 Community install still shadows the VS 2022 Build Tools (`LNK1104 msvcrt.lib`); build from the VS 2022 x64 Native Tools prompt.
- C: has only ~2.6 GB free on this machine (irrelevant to backups, which can't target C:, but worth knowing).
- The space check uses the uncompressed size, so it is conservative. Same-disk partitions (e.g. D: on the system disk) are allowed; the UI warns that clean installs can wipe them.
- There is no native folder picker (it would need `tauri-plugin-dialog`, not approved), so custom folders are entered as paths.
- Very large drive analyses re-walk subtrees on each expand (no cache yet).

## Next Steps (Phase 4, pending approval)
- Restore flow: load `backup_manifest.json`, `winget install --id <id> --silent` (deduped by id), extract blobs to expanded `config_path` / `original_path` with `compressor::extract_blob`, and report per-item results.
- Pre-restore checks: blob presence, checksum verification, existing-file conflict policy.
- Optional: warn when a selected app is running (locked files), native folder picker (needs approval), analysis caching.
