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

## Blob Format (`*.bin`, PFAB v1)
One zstd frame (level 3, multithreaded, content checksum) wrapping:
`"PFAB" | version u8 | root kind u8 (1 dir, 2 file)`, then entries
`tag u8 | path_len u32 LE | path (UTF-8, '/'-separated, relative)`. Tag 1 = directory, tag 2 = file
followed by `size u64 LE | mtime u64 LE | data`. Tag 0 ends the archive. A single-file root is one file entry with an empty path.
Extraction rejects `..`, empty, `\` or `:` path segments.

## Failsafe Rule (CLAUDE.md #4)
- Thresholds live in Rust (`analyzer::RISK_THRESHOLDS`): 1 GiB or 5,000 files, served via `get_risk_thresholds`.
- Unselected data for a folder = its size minus selected folders inside it. OS-owned folders (`C:\Windows`, `Program Files`, `$Recycle.Bin`, ...) count as zero.
- Flagged folders get yellow badges in the tree and a banner. The Backup tab lists the top-most flagged folders and blocks "Start backup" until the user ticks an acknowledgement, which resets whenever that list changes.

## Technical Context
Platform, toolchain, approved dependencies and project structure: see `techContext.md`.