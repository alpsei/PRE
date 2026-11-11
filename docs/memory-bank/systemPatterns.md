# System Architecture & Technical Patterns

## Core Stack
- **Desktop Framework:** Tauri v2
- **Backend Core:** Rust (native OS bindings, Windows Registry, filesystem, `zstd` binary compression)
- **Frontend Layer:** TypeScript + Vite + Tailwind CSS
- **Orchestration / Recovery:** Winget CLI integration + `backup_manifest.json` schema engine

## Data Flow
[Installed Apps / Registry] ──► [Rust System Scanner] ──► [IPC Bridge] ──► [Tauri UI Selection]
[User Files / Partitions]  ──► [Rust Size Analyzer]  ──► [IPC Bridge] ──► [UI Failsafe Checklist]
│
(User Approves)
│
▼
[Binary zstd Compressor] ◄── [Manifest Engine] ◄──────────── [Generate Backup Payload]


## Manifest Standard (`backup_manifest.json`)
Written last (temp file + rename) into `<drive>\PostFormatBackup\<YYYYMMDD-HHMMSS>\` next to the blobs.
The original keys are unchanged; additions are marked `+` (ADL-0006).
{
  "manifest_version": "1.0",
  "created_at": "2026-11-11T15:15:27Z",           // UTC
  "os": "Windows",
  "user_profile": "C:\\Users\\alper",             // + %USERPROFILE% at backup time (profile remap on restore)
  "apps": [
    {
      "id": "Microsoft.VisualStudioCode",         // winget id; null if not in the rule dictionary
      "name": "VS Code",
      "version": "1.95.0",                        // +
      "config_path": "%APPDATA%\\Code\\User",     // null for reinstall-only entries
      "blob_file": "app_vscode.bin",              // null for reinstall-only entries
      "excludes": ["workspaceStorage", "..."],    // +
      "original_size_bytes": 0, "compressed_size_bytes": 0, "file_count": 0   // +
    }
  ],
  "custom_paths": [
    {
      "original_path": "C:\\Users\\...\\Desktop\\dataset",
      "blob_file": "data_dataset.bin",
      "original_size_bytes": 0, "compressed_size_bytes": 0, "file_count": 0   // +
    }
  ],
  "skipped_files": [{ "path": "...", "reason": "..." }]   // + locked/unreadable files
}
- An app with several profile paths has one `apps` entry per path (same `id`); restore must dedupe winget installs by `id`.
- **Split blobs (manifest `1.1`, ADL-0009):** an entry whose blob was split carries
  `"blob_parts": [{ "file": "app_x.bin.part1", "size_bytes": 2147483648 }, { "file": "app_x.bin.part2", "size_bytes": 912345 }]`
  next to its size stats; `blob_file` stays the logical name (`app_x.bin`) and that file does not exist on disk. Entries without `blob_parts` are a single file named `blob_file`, exactly as in 1.0. Part names must be `<blob_file>.part1`, `.part2`, ... in order. The manifest is written as `1.0` unless some blob is split (then `1.1`); agents read both and refuse anything newer.

## Blob Format (`*.bin`, PFAB v1)
The stream below is stored as one file, or cut into 2 GiB parts (`PART_SIZE`, below FAT32's 4 GiB file limit) when larger. The parts are plain byte slices of the same stream: concatenating them in order gives the original, so the checksum still covers the whole blob.

One zstd frame (level 3, multithreaded, content checksum) wrapping:
`"PFAB" | version u8 | root kind u8 (1 dir, 2 file)`, then entries
`tag u8 | path_len u32 LE | path (UTF-8, '/'-separated, relative)`. Tag 1 = directory, tag 2 = file
followed by `size u64 LE | mtime u64 LE | data`. Tag 0 ends the archive. A single-file root is one file entry with an empty path.
Extraction rejects `..`, empty, `\` or `:` path segments.

## Restore Flow (ADL-0007)
1. **Detect:**
   - the launch argument (`PostFormatAgent.exe [--restore] <dir|manifest>`)
   - otherwise a backup next to the exe (the standalone copy lives in `<drive>\PostFormatBackup\`)
   - plus every non-network drive's `PostFormatBackup\*`

   A launch backup opens the Restore tab automatically.
2. **Verify** (`verify_restore`, nothing written):
   - parse the manifest (versions `1.0` and `1.1`)
   - resolve each target
   - check that every blob file exists, and that every part of a split blob exists with the recorded size (a copy cut short is reported by file name)
   - fully decode every blob (parts chained in order): zstd checksum, structure, entry paths, file/byte counts against the manifest
   - count existing files at each target
   - check winget is available

   Any problem blocks the restore.
3. **Install:** `winget install --id <id> --exact --source winget --silent --accept-source-agreements --accept-package-agreements`, once per id (case-insensitive dedupe). Apps with `id: null` are listed for manual reinstall.
4. **Extract:** after the installs, so restored configs replace installer defaults. Each file goes to a `*.pfa-partial` temp file and is renamed into place. Overwrite or keep-existing is per run, and overwriting existing files needs an explicit acknowledgement in the UI.

**Target rules:**
- `config_path` must be `%APPDATA%` / `%LOCALAPPDATA%` / `%USERPROFILE%` + plain relative path, expanded for the *current* user.
- Custom paths under the backup-time `user_profile` (or `X:\Users\<name>` in legacy manifests) are moved onto the current profile.
- Never writes below `%SystemRoot%`, `%ProgramFiles%`, `%ProgramFiles(x86)%` or `%ProgramData%`.
- Blob names must be plain `*.bin` and winget ids must look like `Publisher.Package`.
- **Sandbox:** `sandbox_root` maps `C:\x` to `<sandbox>\C\x` for mock or test restores.

## Failsafe Rule (CLAUDE.md #4)
- Thresholds live in Rust (`analyzer::RISK_THRESHOLDS`): 1 GiB or 5,000 files, served via `get_risk_thresholds`.
- Unselected data for a folder = its size minus selected folders inside it. OS-owned folders (`C:\Windows`, `Program Files`, `$Recycle.Bin`, ...) count as zero.
- Flagged folders get yellow badges in the tree and a banner. The Backup tab lists the top-most flagged folders and blocks "Start backup" until the user ticks an acknowledgement, which resets whenever that list changes.

## Technical Context
Platform, toolchain, approved dependencies and project structure: see `techContext.md`.