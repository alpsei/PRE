# PRE: Post-format Recovery Engine

**Back up what you need before a reinstall, keep your dual-boot system bootable, and get everything back afterwards, on Windows or on Linux.**

PRE is a lightweight desktop agent built with **Rust + Tauri v2**. Before a format it finds your apps, their settings and your personal data and packs them, with a checksum for every piece, into one self-contained folder, `\PRE_RECOVERY\`, on another drive. After the format it verifies the bundle, puts files and settings back immediately (no network needed), then installs your apps and VS Code extensions as soon as the computer is online.

![Step 1: choose what to keep](docs/screenshots/step1-scan.png)

| | |
|---|---|
| **Platforms** | Windows 10 / 11 (x64) today; the cross-OS engine already maps Windows to Ubuntu/Debian, Fedora and Arch (see [Status](#status-and-limits)) |
| **Runtime** | Microsoft Edge WebView2 (built into Windows 11) |
| **Window title** | *Post-Format Agent* (PRE is the project name; the bundled copy is `PRE.exe`) |

---

## Table of Contents
- [Highlights](#highlights)
- [The wizard](#the-wizard)
- [How it works](#how-it-works)
- [Command line](#command-line)
- [Tech stack](#tech-stack)
- [Getting started](#getting-started)
- [Safety model](#safety-model)
- [Bundle format](#bundle-format)
- [Project structure](#project-structure)
- [Testing and VM notes](#testing-and-vm-notes)
- [Status and limits](#status-and-limits)

---

## Highlights

### Zero-touch USB recovery bundle (`\PRE_RECOVERY\`)
- One folder holds everything: `PRE.exe`, `manifest.json` and `blobs\`. It is built in **`PRE_RECOVERY.partial`**, every chunk is re-read from the drive and compared with its **blake3** checksum, and only then is the folder renamed into place. An older bundle stays until the new one is verified, and is put back if the swap fails. A half-written bundle never looks complete.
- Each selected app profile or folder becomes one blob: a **streaming zstd** frame (level 3, multithreaded, content checksum, 1 MiB chunks). Hashing and copying use a fixed **256 KiB** buffer, so memory stays flat however big a blob is.
- **FAT32 sticks work as they are.** A blob over **2 GiB** is split automatically into `.part1`, `.part2`, ...; restore reassembles them and the checksum still covers the whole blob. The destination gets a real test write first.
- Older `PostFormatBackup\<timestamp>\` backups (manifest 1.0 / 1.1) are still detected and restorable.

### Partition-safe unattended install exports
- Optional answer files for an install stick: **`autounattend.xml`** (Windows), **`autoinstall.yaml`** (Ubuntu), **`ks.cfg`** (Fedora). They skip the language and account questions and start `PRE --auto-restore` after the first sign-in or boot.
- **Partitioning always stays manual.** The Windows file has no `DiskConfiguration`; the Ubuntu file lists `storage` and `identity` under `interactive-sections`; the Fedora file has no storage commands. The wizard reads each generated file back and shows whether any disk directive is present, so the "you choose the disk" badge is a check, not a promise.
- Files are also copied to the top of the drive, but never over an answer file that PRE did not write.

### Dual-boot EFI & GRUB guard (`boot_guard`)
- Before the format: a **non-destructive snapshot** of the other systems' `/EFI/*` folders (for example `/EFI/ubuntu`, `/EFI/fedora`), the partition table and the EFI partition's UUID. **`/EFI/Microsoft` is never read for backup and never written on restore** (Windows owns it); the shared `/EFI/Boot` fallback is skipped too.
- After the format: missing or overwritten files are put back, missing firmware boot entries are re-registered (append only, the default boot order is never changed), and every file is checked against its blake3 first.
- If the EFI partition's **UUID changed**, Linux that mounts it by UUID would drop to emergency mode. PRE says so, writes **`fix_fstab_uuid.sh`** (it edits only the EFI line of `/etc/fstab`, after saving a backup copy) and shows it in the restore step.
- All machine access goes through a `BootOps` trait; the real Windows implementation uses PowerShell, `mountvol` and `bcdedit`.

### Cross-OS migration engine (Windows <-> Linux)
- A bidirectional **78-app `packages_map.json`** (winget, apt, dnf, pacman, Flatpak) classifies every app as `ExactMatch`, `AlternativeAvailable` (with substitutes) or `OsExclusive`. Nothing is silently dropped; an optional `\PRE_RECOVERY\packages_map.json` extends or overrides it.
- **Config and dotfile translation** moves only what works on the other system, for example `%APPDATA%\Code\User` <-> `~/.config/Code/User`, `.gitconfig`, `~/.ssh` (restored with mode 700/600), Blender and OBS user content, browser bookmarks. Registry entries, OS-specific binaries (`.dll`, `.exe`, `.so`, ...) and data encrypted with the Windows user key (browser cookies, saved logins, Chromium `Local State`) are never migrated, and every skip is reported with its reason.
- **VS Code extensions** travel as a list of validated IDs (`publisher.name`) and are reinstalled through the editor's CLI. The native extension folders are never copied across systems.

### Four-step wizard and dual-track restore
- A guided wizard replaces the old tabs: **Scan and select**, **Safety check**, **Build the bundle**, **Restore**.
- **Track A (offline, immediate):** files and settings, `HKCU\Software` registry entries (Windows to Windows only), and boot-guard recovery.
- **Track B (online):** probes the network **every 3 seconds, for as long as it takes**, then installs packages in batches and VS Code extensions, with retries. Every pending item has **Skip** and **Retry now**.
- A **blake3 gate** runs first: every chunk is verified in parallel before a single file, registry key, EFI entry or package command. The first damaged chunk stops everything and is named.
- A prominent **dry run** checks everything and changes nothing.

### Still here from earlier versions
- Registry-based app discovery (HKLM, WOW6432Node, HKCU) mapped to winget IDs and settings locations for popular apps, with cache and log exclusions.
- **Failsafe risk badges:** unselected folders of 1 GB or 5,000 files are flagged, and the build waits for your confirmation.
- Silent `winget install --id <ID> --exact --source winget --silent ...`, once per ID, with profile remapping onto the new user profile.

---

## The wizard

### 1. Scan and select
Pick the system you will restore onto (Windows, Ubuntu / Debian, Fedora, Arch). Every scanned app shows a compatibility badge and where its settings will go, or why they stay behind. Tick folders in the lazy tree; large folders you leave out are flagged in amber.

### 2. Safety check
![Step 2: safety check](docs/screenshots/step2-safety.png)

Check the EFI partition (read-only, needs administrator rights) to see which boot folders will be backed up, with `/EFI/Microsoft` marked untouched. Choose which install files to generate; the partition-safety verdict is computed from the generated text.

### 3. Build the bundle
![Step 3: build the bundle](docs/screenshots/step3-build.png)

Choose the USB drive. The **pre-flight summary** shows the selection, the estimated compressed size, free space **including the bundle that is already there** (it is kept until the new one verifies), and whether FAT32 splitting applies. The gauge in the left rail shows how the bundle sits on the drive, with a tick at every 2 GiB part, and doubles as the progress bar: blue while compressing, green while every chunk is read back and checked. Live throughput and ETA come from the same telemetry the restore uses.

### 4. Restore
![Step 4: restore](docs/screenshots/step4-restore.png)

Opens by itself when PRE starts with `--auto-restore`, and can be opened manually for any `\PRE_RECOVERY\` or legacy `\PostFormatBackup\` bundle. **Track A** and **Track B** run side by side with live status; when the EFI partition's UUID changed, a rescue card shows `fix_fstab_uuid.sh` with a Copy button.

> The screenshots above come from the **sample-data preview** (`npm run preview:mock`), not from a real machine.

---

## How it works

```mermaid
flowchart LR
    subgraph BUILD["Build (before the format)"]
        A[Scan apps and folders] --> B[Select + safety check]
        B --> C[Stage in PRE_RECOVERY.partial<br/>zstd blobs + blake3<br/>boot snapshot + answer files]
        C --> D[Re-read every chunk<br/>then rename into place]
    end
    D --> E[("\PRE_RECOVERY\<br/>PRE.exe · manifest.json<br/>blobs\ · boot_guard\ · unattend\")]
    subgraph RESTORE["Restore (after the format)"]
        F[blake3 gate<br/>every chunk, in parallel] --> G[Plan + full decode<br/>read-only]
        G --> H[Track A: files · registry · boot guard]
        H --> I[Track B: wait for network every 3 s<br/>packages · VS Code extensions]
    end
    E --> F
```

All heavy work (registry, filesystem, compression, hashing, EFI, package managers) runs in **Rust**. The TypeScript frontend only draws the UI and talks to Rust through typed commands and events. Everything that touches the machine sits behind a trait (`Installer`, `NetProbe`, `Clock`, `BootOps`, `RegistryOps`, ...), so the whole pipeline is tested with mocks and temp folders.

---

## Command line

```text
PRE --auto-restore [--bundle <dir>] [--target-user <name>] [--dry-run] [--headless | --window]
```

| Flag | Meaning |
|---|---|
| `--auto-restore` | Restore from a bundle. Without `--bundle`, the bundle is found next to the program: `manifest.json` beside it, a `PRE_RECOVERY\` folder, or the newest `PostFormatBackup\<timestamp>\`. |
| `--bundle <dir>` | A `\PRE_RECOVERY\` folder, a legacy backup folder, or its manifest. |
| `--target-user <name>` | Whose home gets the files. **Required on Linux** (the service runs as root); on Windows it can only be the signed-in user. System accounts (uid below 1000) are refused. |
| `--dry-run` | Verify and report; change nothing, and do not wait for the network. |
| `--headless` | On Windows, run without a window (log lines go to stdout and `pre-auto-restore.log`). |
| `--window` | On Linux, open the window (the default there is headless, for the root `systemd` service). |

Windows opens the wizard on the restore step and starts by itself. Exit codes of the headless run: `0` ok, `1` finished with failures, `2` usage or unusable bundle, `3` integrity gate failed (nothing written), `130` cancelled. Existing files are **kept**, never overwritten, in an unattended restore.

---

## Tech stack

| Layer | Technology | Purpose |
|---|---|---|
| Desktop framework | **Tauri v2** | Native window, IPC and events, WebView2 frontend |
| Backend | **Rust** (edition 2024) | All system access and heavy work |
| Compression | `zstd` (`zstdmt`) | Streaming, multithreaded blobs with content checksums |
| Integrity | `blake3`, `rayon` | Parallel per-chunk checksums |
| Registry | `winreg`, `reg.exe` | App discovery; HKCU capture and restore |
| Filesystem | `walkdir` | Sizes, file counts, packaging walk |
| Serialization | `serde` / `serde_json` | Manifest schema, IPC payloads |
| Frontend | **TypeScript** (strict) + **Vite** | Wizard, no UI framework |
| Styling | CSS tokens (Tailwind v4 reset) | Warm-neutral light design, system fonts only (works offline) |
| Installs | winget, apt, dnf, pacman, Flatpak, VS Code CLI | Behind the `Installer` trait |

---

## Getting started

### Prerequisites
| Tool | Notes |
|---|---|
| [Rust](https://rustup.rs) (stable, `x86_64-pc-windows-msvc`) | `winget install Rustlang.Rustup` |
| Visual Studio 2022 Build Tools | Workload **"Desktop development with C++"** |
| [Node.js](https://nodejs.org) + npm | For Vite, TypeScript and the Tauri CLI |
| WebView2 Runtime | Preinstalled on Windows 11 |

> **Several Visual Studio installs?** Rust may pick one that has the linker but no C++ libraries (`LNK1104: cannot open file 'msvcrt.lib'`). Build from the **x64 Native Tools Command Prompt for VS 2022**.

```powershell
git clone https://github.com/alpsei/PRE.git
cd PRE
npm ci
```

```powershell
npm run tauri dev                          # run the app with hot reload
npm run tauri build -- --no-bundle         # portable exe only
npm run tauri build                        # exe + NSIS and MSI installers
npm run build                              # type-check and build the frontend only
npm run preview:mock                       # look at the wizard in a browser with sample data (no backend)
```

`npm run preview:mock` serves a build that answers every call with sample data (`?mock`). It never touches your computer and is not part of the normal bundle. Handy deep links: `&step=1..4`, `&drive=E`, `&autorestore`, `&dry`, `&scenario=uuid|damaged|offline`.

> **Low on space on C:?** A debug `target/` can reach ~6 GB: `set CARGO_TARGET_DIR=D:\pre-build-target`.

---

## Safety model

| Risk | Safeguard |
|---|---|
| Forgetting a dataset or photo folder | Risk badges for unselected data of 1 GB / 5,000 files or more, plus a required confirmation |
| Backing up to the disk that gets wiped | The Windows drive is refused as a destination |
| Running out of space | Free space checked against the uncompressed size, the bundle already on the drive and a 256 MB margin |
| A half-written or damaged bundle | Staging folder + re-read of every chunk before the rename; the blake3 gate before any restore write |
| Linux stops booting after the reinstall | `boot_guard` snapshot and recovery; `/EFI/Microsoft` never touched; UUID-change rescue script |
| An installer wiping a partition | Answer files never contain disk directives (checked on the generated text); installers keep asking |
| Malicious or odd manifests | Targets limited to the user profile (or the target user's home on Linux); `..` rejected; Windows, Program Files and ProgramData never written; package and extension IDs validated; registry limited to `HKCU\Software` with `Run`, `Policies`, `Winlogon` and similar keys refused |
| Windows-only data on Linux | Registry, binaries and DPAPI-encrypted browser data are skipped and reported |
| Half-written files on a crash | Each file goes to a temp name and is renamed into place |
| Overwriting newer local files | Unattended restores keep existing files and report them |

---

## Bundle format

```
E:\PRE_RECOVERY\
├── PRE.exe                  # the portable agent (checksummed)
├── manifest.json            # version 2.0
├── blobs\                   # app_*.bin / data_*.bin (or *.partN on FAT32)
├── boot_guard\              # optional: snapshot.json + efi\<name>\ copies, fix_fstab_uuid.sh if needed
└── unattend\                # optional: autounattend.xml, autoinstall.yaml, ks.cfg
```

`manifest.json` (2.0) keeps the 1.x keys and adds a blake3 for every blob (or part), the bundled agent, the OS the bundle was made on (`target_os`), the captured registry values (`registry`) and the VS Code extension list (`vscode_extensions`). A 2.0 manifest without checksums is refused. Versions 1.0 and 1.1 (`backup_manifest.json`, no checksums) are still read; their only protection is the full decode, and the restore says so.

A `.bin` blob is one zstd frame with a content checksum around a minimal archive:
```
"PFAB" | version u8 | root kind u8 (1 = directory, 2 = single file)
entry*: tag u8 | path_len u32 LE | path (UTF-8, '/'-separated, relative)
        tag 1 = directory
        tag 2 = file → size u64 LE | mtime u64 LE | data
tag 0 = end of archive
```
Extraction rejects `..`, empty, `\` and `:` path segments.

---

## Project structure
```
├── index.html, vite.config.ts
├── src/                       # Frontend: UI only, no OS access
│   ├── wizard.ts, step1..4.ts # rail + the four steps
│   ├── apps.ts, storage.ts    # app list with badges, folder tree + failsafe risk logic
│   ├── gauge.ts, state.ts     # bundle gauge, choices shared between steps
│   ├── ipc.ts, types.ts, dom.ts
│   ├── mock.ts                # sample data (preview build only)
│   └── styles.css
├── src-tauri/src/             # Backend: all heavy work
│   ├── lib.rs, main.rs, commands.rs, models.rs
│   ├── cli.rs                 # --auto-restore flags and bundle discovery
│   ├── pipeline.rs            # blake3 gate, plan, Track A / Track B, telemetry
│   ├── backup.rs, restore.rs, compressor.rs, manifest.rs
│   ├── recovery/              # bundle layout, staging, blake3
│   ├── boot_guard/            # EFI snapshot, recovery, fstab fix, BootOps (+ Windows impl)
│   ├── migrate/               # packages_map.json, path rules, VS Code extensions
│   ├── unattend/              # autounattend.xml, autoinstall.yaml, ks.cfg, safety checks
│   ├── registry.rs, host.rs   # registry capture/restore; real clock, probe, installers
│   ├── preview.rs             # read-only wizard previews
│   └── scanner/, analyzer.rs, storage.rs
└── docs/                      # component map, screenshots
```

---

## Testing and VM notes

```powershell
cd src-tauri
cargo test          # 250 tests, all with mocks and temp folders
cargo check --all-targets
cd ..
npm run build       # type-check + bundle the frontend
```

The unit tests never touch the registry, the EFI partition, winget or the network. Opt-in host tests (`host_smoke`, `host_backup_restore_e2e`, `host_winget_version`) read the real machine and are ignored by default.

**Trying the real paths: use a virtual machine.** The pieces that change a machine are written but were never run by the developer on a real system:
- *Windows VM (UEFI, with a second virtual disk for the bundle):* build a bundle, reinstall or use a fresh VM, run `PRE.exe --auto-restore --dry-run` first, then without `--dry-run`. Check the registry entries, winget installs and the boot-guard report.
- *Dual-boot VM (Windows + Ubuntu on one UEFI disk):* take the boot snapshot, reinstall Windows (this overwrites the Ubuntu boot files), run the restore as administrator, and check that Ubuntu boots again. If the ESP's UUID changed, run the generated `fix_fstab_uuid.sh` from a live USB.
- *Linux first boot:* the answer files install a `systemd` service that runs `PRE --auto-restore --bundle ... --target-user ...` as root. A native Linux build of `PRE` is not produced yet, so this path is untested.

---

## Status and limits

- **Phase A (Windows runtime and the cross-OS logic) is implemented.** Steps 1 to 6 are covered by tests and type checks. The wizard has been reviewed only through the sample-data preview, not against the real backend on a real machine.
- **Compile-checked only so far:** the real Windows bindings (`reg.exe`, `bcdedit`, `mountvol`, winget), the Linux installers (apt, dnf, pacman, Flatpak), `chown`/`chmod` handling and the `/etc/passwd` and `os-release` lookups.
- **Phase B (not started):** a Linux implementation of `BootOps` (`lsblk`, `efibootmgr`, `/boot/efi`) and a native Linux build of `PRE`.
- **Registry capture** covers only per-app `HKCU\Software` keys with a rule (7-Zip and VLC so far).
- **Browser profiles:** Chrome, Edge and Brave bookmarks migrate to Linux; Firefox's profile folder does not yet.
- **No native folder picker:** custom folders are typed as paths or picked in the tree.
- A finished item cannot be retried from the UI; only items still waiting can be skipped or retried.
- Some installers may still show a UAC prompt even when silent; Windows 10 may need the WebView2 runtime.

---
## Support

If you find this project helpful, you can support its open-source development:

[![Support on Kreosus](https://img.shields.io/badge/Kreosus-Support_Me-E91E63?style=for-the-badge)](https://kreosus.com/alpsei)

<sub>A clickable component map is in [`docs/map.html`](docs/map.html).</sub>

