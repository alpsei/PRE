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

## [ADL-0009] Split Blobs for FAT32 Targets
- **Decision:**
  - The compressed stream of each item is written through a `SplitWriter` that starts a new file every `PART_SIZE` (2 GiB): `app_x.bin.part1`, `.part2`, ... Splitting happens on the *compressed byte stream*, not inside the archive, so the PFAB format and the zstd checksum are unchanged. A blob that fits in one part keeps its plain `.bin` name.
  - Restore reads the parts through one chained reader (`PartsReader`), so verify and extract work the same for split and unsplit blobs.
  - The manifest records `blob_parts` (name + size per part). It is written as version `1.1` only when a blob is split, otherwise `1.0`. Agents read `1.0` and `1.1`; an older agent refuses `1.1` instead of failing on a missing `.bin`.
  - Restore checks part names (`<blob_file>.partN`, in order) and sizes before decoding.
  - The drive check treats every file system alike (FAT32, exFAT, NTFS). It reads the file system name for display, runs a bounded test write (catches write-protected or read-only media before a long backup), and notes that FAT-family volumes get split blobs. `PROBE_TIMEOUT` was raised from 4 s to 10 s so a slow-to-wake USB drive is not shown as "not responding".
  - A failed or cancelled blob removes its parts.
- **Rationale:** FAT32 cannot store a file of 4 GiB or more, and reformatting a user's stick is not acceptable. 2 GiB leaves a wide margin and is the size the user asked for. Splitting the stream keeps the integrity guarantees (one checksum for the whole blob) and keeps old backups readable. Versioning the manifest only when needed keeps ordinary backups compatible with older agents. Naming the missing or truncated part in the error makes a partial copy to or from a USB stick easy to diagnose.

## [ADL-0008] Main Thread Stays Free: Bounded Device Access
- **Decision:**
  - Any Tauri command that touches drives, paths or the registry must be `async` and go through `run_blocking`. Plain `fn` commands run on the main thread and are reserved for instant work.
  - Anything that talks to a device that may stall (drive probes, shell-folder checks, per-drive backup searches) goes through `storage::run_bounded`: one thread per job and a deadline (`PROBE_TIMEOUT`, 4 s). Timed-out jobs are abandoned.
  - Unusable drives are reported (`ready: false` + note), never silently dropped.
  - The process sets `SEM_FAILCRITICALERRORS` at startup.
- **Rationale:** a single half-removed USB drive froze the whole app, including at launch, because a Win32 call blocked the UI thread. Win32 disk calls cannot be cancelled, so the only safe options are to keep them off the main thread and to stop waiting for them. Showing the drive as not ready tells the user why it can't be selected.

## [ADL-0007] Restore Engine & Standalone Execution
- **Decision:**
  - **Verify first:** restore is two-phase. A full verification pass (checksum, structure, paths, counts) must pass for *every* blob before any install or write; one bad blob blocks everything.
  - **Install, then extract:** apps are installed before extraction, once per winget id, with `--exact --source winget` added to the requested silent/accept flags.
  - **Installer abstraction:** installs go through an `Installer` trait so tests use a fake.
  - **Manifest-driven paths are constrained:** profile-env templates only; system folders are refused.
  - **Profile remap:** custom paths are moved to the new user profile using the new manifest field `user_profile`.
  - **Atomic writes:** per-file temp file + rename.
  - **Sandbox mode:** redirects all writes for mock or test restores.
  - **Standalone copy:** after each backup the agent copies itself to `<drive>\PostFormatBackup\PostFormatAgent.exe`. On launch it auto-detects the backup next to it and opens Restore.
  - **One job at a time:** a single `JobState` serializes backup, verify and restore, and `cancel_job` cancels whichever is running.
- **Rationale:**
  - A manifest or blob on an external drive could be damaged or tampered with, so nothing is trusted until verified, and paths are confined to per-user locations.
  - Installing first lets restored settings win over installer defaults.
  - Carrying the agent with the backup means the user needs nothing else after a clean install. The release exe is ~5 MB, and WebView2 ships with Windows 11.