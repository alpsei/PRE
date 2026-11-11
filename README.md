# PRE — Post-format Recovery Engine

**Back up everything you need before reinstalling Windows, and get it all back afterwards in one run.**

PRE is a lightweight Windows desktop agent built with **Rust + Tauri v2**. Before a format it finds your installed apps, their settings and your personal data, and packs them into verified `zstd` blobs on another drive. After the format it reinstalls your apps silently through **winget** and puts every setting and file back where it was.

| | |
|---|---|
| **Binary size** | ~5 MB portable `.exe` (release build) |
| **Memory** | ~30 MB working set |
| **Platform** | Windows 10 / 11 (x64) |
| **Runtime** | Microsoft Edge WebView2 (built into Windows 11) |

> The app window is titled **Post-Format Agent**; PRE is the project name.

---

## Table of Contents
- [Key Features](#key-features)
- [How It Works](#how-it-works)
- [Tech Stack](#tech-stack)
- [Getting Started](#getting-started)
- [Usage Guide](#usage-guide)
- [Safety Model](#safety-model)
- [Backup Format](#backup-format)
- [Project Structure](#project-structure)
- [Testing](#testing)
- [Known Limitations](#known-limitations)

---

## Key Features

### 🔍 Automated app & AppData discovery
- Scans the Windows Registry `Uninstall` keys in **HKLM (64-bit and 32-bit/WOW6432Node)** and **HKCU**. It hides system components, patches and child entries, just as *Apps & features* does.
- A fixed rule dictionary maps popular apps to their **winget ID** and their **settings locations** under `%APPDATA%`, `%LOCALAPPDATA%` or `%USERPROFILE%`. It covers VS Code (+ Insiders), Brave, Chrome, Edge, Firefox, Discord, Slack, Telegram, Git, JetBrains IDEs (IntelliJ, PyCharm, WebStorm, Rider, CLion, GoLand), Notepad++, OBS Studio, PowerToys, VLC and 7-Zip.
- **Cache and log exclusions** keep the backup small. Examples: `Cache`, `Code Cache`, `GPUCache`, `CacheStorage` and the Dawn/Shader caches in every Chromium/Electron profile, and `workspaceStorage`/`logs` in VS Code. Each excluded folder is listed in the UI.
- User folders (Desktop, Documents, Downloads, Pictures, Videos, Music) are read from the registry, so **OneDrive-redirected folders** are found correctly.

### 📦 High-speed zstd packaging with verified integrity
- Each selected app profile or folder becomes one `.bin` blob: a single **zstd** frame (level 3, multithreaded) with a built-in **content checksum**.
- **FAT32 USB sticks work as-is, with no reformat.** FAT32 cannot store a file of 4 GB or more, so any blob that grows past **2 GB** is split automatically into `app_x.bin.part1`, `app_x.bin.part2`, … Restore reassembles the parts transparently, and the checksum still covers the whole blob. The destination is checked with a real test write, so a write-protected stick is caught before the backup starts.
- Restore decodes every blob fully **before** touching the system: checksum, archive structure, every entry path, and file/byte counts against the manifest.
- Round trips are tested to be **byte-identical**, both on synthetic data and on real profiles (`.gitconfig`, OBS Studio, project folders).

### ⚠️ Failsafe risk badges
- Any folder whose **unselected** contents reach **1 GB or 5,000 files** gets a yellow badge in the storage tree. A banner lists the top-most flagged folders.
- The count is selection-aware: picking a subfolder lowers its parent's risk. OS-owned folders (`C:\Windows`, `Program Files`, `$Recycle.Bin`, …) are exempt.
- **Start backup** stays disabled until you confirm the flagged folders. The confirmation resets whenever that list changes.

### 🚀 Silent winget reinstall & AppData restore
- Reinstalls every recognized app with
  `winget install --id <ID> --exact --source winget --silent --accept-source-agreements --accept-package-agreements`.
  Each ID is installed **exactly once**, even if the app has several settings folders.
- Apps are installed **first**, then settings are extracted, so your configuration replaces the installer's defaults.
- Paths are expanded for the **new** user profile. Folders backed up from `C:\Users\OldName\…` are moved to the current profile automatically.
- **Standalone recovery:** every backup puts a copy of the agent (`PostFormatAgent.exe`) next to it. After the format, run it from the backup drive and it opens the Restore screen with your backup already selected.

---

## How It Works

```mermaid
flowchart LR
    subgraph PRE_FORMAT["① Pre-Format Packaging"]
        A[Registry scan<br/>HKLM + HKCU] --> C[Selection UI<br/>apps · folders · risk badges]
        B[AppData rule map<br/>+ folder size analyzer] --> C
        C --> D[Plan validation<br/>space · system drive · nesting]
        D --> E[zstd packer<br/>.bin blobs + checksum]
    end

    E --> F[("E:\PostFormatBackup\YYYYMMDD-HHMMSS\<br/>backup_manifest.json<br/>app_*.bin · data_*.bin<br/>+ PostFormatAgent.exe")]

    subgraph POST_FORMAT["② Post-Format Restoration"]
        G[Auto-detect backup<br/>next to exe / on drives] --> H[Verify every blob<br/>checksum · paths · counts]
        H --> I[winget silent install<br/>once per app ID]
        I --> J[Extract to %APPDATA% /<br/>%LOCALAPPDATA% / original paths]
    end

    F --> G
```

1. **Scan:** Rust reads the registry, matches apps against the rule dictionary and measures folders with `walkdir`.
2. **Select:** the UI shows apps and a folder tree. Risk badges flag large unselected data.
3. **Plan:** Rust checks free space against the uncompressed size, refuses the Windows system drive, and drops nested or duplicate selections.
4. **Package:** blobs are streamed through zstd into a timestamped folder. `backup_manifest.json` is written last, and atomically.
5. **Restore:** after reinstalling Windows, the agent verifies the whole backup, reinstalls apps, then extracts every blob to its original location.

All heavy work (registry, filesystem, compression, winget) runs in **Rust**. The web frontend only handles the UI and talks to Rust through typed IPC commands.

---

## Tech Stack

| Layer | Technology | Purpose |
|---|---|---|
| Desktop framework | **Tauri v2** | Native window, IPC bridge, WebView2 frontend |
| Backend | **Rust** (edition 2024) | All system access and heavy work |
| Compression | [`zstd`](https://crates.io/crates/zstd) (`zstdmt`) | Multithreaded blob compression with content checksums |
| Registry | [`winreg`](https://crates.io/crates/winreg) | Installed-app discovery, user shell folders |
| Filesystem | [`walkdir`](https://crates.io/crates/walkdir) | Folder sizes, file counts, packaging walk |
| Serialization | `serde` / `serde_json` | Manifest schema and IPC payloads |
| Frontend build | **Vite** | Dev server and bundling |
| UI language | **TypeScript** (strict) | Selection tree, risk logic, views |
| Styling | **Tailwind CSS v4** (`@tailwindcss/vite`) | UI styling |
| App installs | **Winget CLI** | Silent post-format reinstall |
| Drive info | `kernel32` FFI | Drive list, labels, free space (no extra crates) |

---

## Getting Started

### Prerequisites
| Tool | Notes |
|---|---|
| [Rust](https://rustup.rs) (stable, `x86_64-pc-windows-msvc`) | `winget install Rustlang.Rustup` |
| Visual Studio 2022 Build Tools | Workload **"Desktop development with C++"** (MSVC linker + Windows SDK) |
| [Node.js](https://nodejs.org) + npm | For Vite / TypeScript / Tauri CLI |
| WebView2 Runtime | Preinstalled on Windows 11 |

```powershell
winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

> **Several Visual Studio installs?** If a newer VS install has the linker but no C++ libraries, Rust may pick it and fail with `LNK1104: cannot open file 'msvcrt.lib'`. Build from the **x64 Native Tools Command Prompt for VS 2022**, or add the C++ workload to that install.

### Clone & install
```powershell
git clone https://github.com/alpsei/PRE.git
cd PRE
npm install
```

### Run in development
```powershell
npm run tauri dev
```

### Build
```powershell
# Portable executable only (~5 MB): target\release\post-format-agent.exe
npm run tauri build -- --no-bundle

# Portable exe + NSIS and MSI installers
npm run tauri build
```

> **Low on space on C:?** A debug `target/` folder can reach ~6 GB. Point the build at another drive:
> `set CARGO_TARGET_DIR=D:\pre-build-target`

---

## Usage Guide

### 1. Before formatting: create a backup
Plug in an **external drive or USB flash drive** (or use a secondary partition), then launch PRE.

1. **Applications & Profiles:** recognized apps with settings on disk are preselected. Each shows its winget ID, settings path, size after exclusions, and the exclusion rules applied. Toggle apps as needed; unrecognized apps can still be ticked and are listed in the manifest for manual reinstall.
2. **User Data & Storage Tree:** tick the folders to keep (Desktop, Documents, …, any custom path, or folders on any drive). **Check every yellow ⚠ badge.** A badge means a large amount of data in that folder is *not* selected and will be lost when you format.
3. **Backup Destination:**
   - Pick the target drive. The Windows drive is disabled.
   - Click **Review plan**. It shows each source, the space needed versus free space, and any blocking problems.
   - Confirm any flagged folders you are deliberately leaving out.
   - Click **Start backup**, which shows live progress and has a Cancel button.

The result looks like:
```
E:\PostFormatBackup\
├── PostFormatAgent.exe              ← run this after the format
└── 20261111-153248\
    ├── backup_manifest.json
    ├── app_brave.bin
    ├── app_microsoft_visual_studio_code_user.bin
    ├── app_git.bin
    └── data_documents.bin
```

> 💡 Close browsers, Discord and similar apps before backing up. Files they keep locked are skipped and listed in the result, never silently corrupted.

> ⚠️ A clean Windows install can delete **every partition on the system disk**. An external drive is the safest destination.

### 2. After formatting: restore
1. Make sure **winget** works (`winget --version`). On a fresh install you may need to update **App Installer** from the Microsoft Store.
2. Plug in the backup drive and run **`E:\PostFormatBackup\PostFormatAgent.exe`**. It finds the backup and opens the **Restore** tab.
   You can also launch it with a path: `PostFormatAgent.exe --restore E:\PostFormatBackup\20261111-153248`
3. Choose the options:
   - **Install apps with winget:** silent installs, one per app.
   - **Overwrite existing files:** needed so your settings replace installer defaults.
   - *Advanced:* **test restore into a folder**, a sandbox that writes everything below a folder of your choice instead of the real locations.
4. Click **Verify backup**. Every blob is fully decoded and checked, and any existing files at the targets are counted. Nothing is written yet.
5. Optionally click **Dry run** to see exactly what would be installed and written.
6. Click **Restore**, after confirming the overwrite of existing files if asked. The report lists every app's install status and every restored location.

> If an installer starts its app straight away (e.g. Discord), that app's settings may be locked and reported as failed. Close the app and run **Restore** again with *Install apps* turned off.

---

## Safety Model

| Risk | Safeguard |
|---|---|
| Forgetting a dataset or photo folder | Risk badges for unselected data ≥ 1 GB / 5,000 files, plus a required confirmation |
| Backing up to the disk that gets wiped | System drive refused as destination; external drive recommended |
| Running out of space mid-backup | Free space checked against the **uncompressed** size + 256 MB margin, re-checked at start |
| Backup folder inside a selected source | Detected and blocked |
| Locked or changing files | Skipped or zero-padded and **listed** in `skipped_files`, never silently corrupted |
| Corrupted or tampered blob | Checksum + structure verification of **all** blobs before **any** install or write |
| Malicious paths in a manifest | Settings paths limited to `%APPDATA%` / `%LOCALAPPDATA%` / `%USERPROFILE%`; `..` rejected; never writes into Windows, Program Files or ProgramData; winget IDs validated |
| Half-written files on crash | Each file written to a temp file and renamed into place; manifest written atomically |
| Overwriting newer local files | Existing files counted and shown during verification; overwrite needs confirmation, or keep-existing mode |

---

## Backup Format

### `backup_manifest.json`
```jsonc
{
  "manifest_version": "1.0",
  "created_at": "2026-11-11T15:32:48Z",
  "os": "Windows",
  "user_profile": "C:\\Users\\alper",          // used to move custom paths onto the new profile
  "apps": [
    {
      "id": "Microsoft.VisualStudioCode",       // winget ID (null = manual reinstall)
      "name": "Microsoft Visual Studio Code (User)",
      "version": "1.95.0",
      "config_path": "%APPDATA%\\Code\\User",   // null for reinstall-only apps
      "blob_file": "app_microsoft_visual_studio_code_user.bin",
      "excludes": ["workspaceStorage", "History", "CachedData", "logs"],
      "original_size_bytes": 12345678, "compressed_size_bytes": 2345678, "file_count": 420
    }
  ],
  "custom_paths": [
    {
      "original_path": "C:\\Users\\alper\\Documents",
      "blob_file": "data_documents.bin",
      "original_size_bytes": 0, "compressed_size_bytes": 0, "file_count": 0
    }
  ],
  "skipped_files": [{ "path": "…", "reason": "…" }]
}
```

### Split blobs (manifest 1.1)
A blob larger than 2 GB is stored as ordered `<blob_file>.part1`, `.part2`, … (the plain `.bin` file does not exist). The manifest entry then lists them, and restore checks that every part is present with the recorded size before decoding anything:
```jsonc
"blob_file": "data_documents.bin",
"blob_parts": [
  { "file": "data_documents.bin.part1", "size_bytes": 2147483648 },
  { "file": "data_documents.bin.part2", "size_bytes": 912345678 }
]
```
`manifest_version` is `"1.1"` only when a backup contains a split blob; otherwise it stays `"1.0"`. When copying a backup, copy **all** parts.

### `.bin` blobs (PFAB v1)
One zstd frame with a content checksum, wrapping a minimal archive (stored as one file, or cut into 2 GB parts):
```
"PFAB" | version u8 | root kind u8 (1 = directory, 2 = single file)
entry*: tag u8 | path_len u32 LE | path (UTF-8, '/'-separated, relative)
        tag 1 = directory
        tag 2 = file → size u64 LE | mtime u64 LE | data
tag 0 = end of archive
```

---

## Project Structure
```
├── index.html                 # UI shell (four tabs)
├── src/                       # Frontend: UI only, no OS access
│   ├── apps.ts                # Applications & Profiles tab
│   ├── storage.ts             # Storage tree + failsafe risk logic
│   ├── backup.ts              # Destination, plan review, progress
│   ├── restore.ts             # Detection, verification, dry run, restore
│   ├── ipc.ts / types.ts      # Typed IPC wrappers, mirrors of Rust models
│   └── dom.ts                 # DOM helpers, formatting, risk badge
├── src-tauri/src/             # Backend: all heavy work
│   ├── scanner/               # registry.rs (Uninstall keys), appdata_map.rs (rule dictionary)
│   ├── analyzer.rs            # Shared walk, sizes, risk thresholds
│   ├── storage.rs             # User shell folders, drives, free space
│   ├── backup.rs              # Plan validation + packaging orchestration
│   ├── compressor.rs          # PFAB zstd writer / verifier / extractor
│   ├── manifest.rs            # Manifest schema, atomic writer
│   ├── restore.rs             # Detection, verification, winget, extraction
│   └── commands.rs            # Tauri IPC commands
└── docs/memory-bank/          # Architecture docs & decision log (ADL-0001…0007)
```

---

## Testing
```powershell
cd src-tauri

# Unit + integration tests (33): rules, analyzer, blob round trips,
# corruption/path-traversal rejection, plan validation, full mock restore
cargo test

# Opt-in host tests
cargo test host_smoke -- --ignored --nocapture            # real registry / AppData / drive scan
cargo test host_winget_version -- --ignored --nocapture   # read-only winget check

# Real backup to a drive, then full restore into a temp sandbox, compared byte-for-byte
$env:PFA_E2E_TARGET = "D:\"
cargo test host_backup_restore_e2e -- --ignored --nocapture
```
The end-to-end tests use a fake installer (no apps are actually installed) and remove the backups they create.

---

## Known Limitations
- **Windows only.** Network drives are not auto-scanned for backups.
- **App recognition is rule-based:** apps outside the dictionary are listed for manual reinstall rather than mapped through winget.
- **No native folder picker yet:** custom folders are entered as paths.
- **Space check is conservative:** it uses the uncompressed size.
- **UAC prompts:** some installers may still show one even in silent mode.
- **Windows 10:** may need the WebView2 runtime installed before running the standalone exe.

---

<sub>Architecture decisions are documented in [`docs/memory-bank/decisionLog.md`](docs/memory-bank/decisionLog.md).</sub>
