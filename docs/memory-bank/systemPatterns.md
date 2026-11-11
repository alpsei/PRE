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
{
  "manifest_version": "1.0",
  "created_at": "ISO-TIMESTAMP",
  "os": "Windows",
  "apps": [
    {
      "id": "Microsoft.VisualStudioCode",
      "name": "VS Code",
      "config_path": "%APPDATA%\\Code\\User",
      "blob_file": "app_vscode.bin"
    }
  ],
  "custom_paths": [
    {
      "original_path": "C:\\Users\\...\\Desktop\\dataset",
      "blob_file": "custom_dataset.bin"
    }
  ]
}

## Technical Context
Platform, toolchain, approved dependencies and project structure: see `techContext.md`.