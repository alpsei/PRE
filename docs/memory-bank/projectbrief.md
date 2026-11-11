# Project Brief: Post-Format Agent

## Mission
A lightweight Windows desktop agent that captures everything a user needs before reinstalling Windows (installed apps, app profiles/configs and personal data) and restores it automatically after the format.

## Problem
Reinstalling Windows means hours of re-downloading software, redoing preferences and extensions, and finding forgotten datasets or photos. Existing profile backup tools are static, heavy or hard to use.

## Scope
1. **Discover:** detect installed apps (Windows Registry), map them to winget IDs and to known AppData/LocalAppData config locations.
2. **Select:** a guided GUI with two tabs: *Applications & Profiles* and *User Data & Storage Tree*. Large unselected directories are flagged so no data is lost by accident.
3. **Package:** compress the selected app configs and custom paths into `zstd` binary blobs, described by `backup_manifest.json`, on a validated target partition.
4. **Restore:** after the OS reinstall, read the manifest, reinstall apps silently through winget, and unpack the blobs to their original locations.

## Non-Goals
- Full disk imaging or system-state (OS, drivers) cloning.
- AI-based guessing of which data matters (ADL-0003: rule-based mapping + explicit user selection only).
- Non-Windows platforms.

## Success Criteria
- Small installer (~3-5 MB) and low memory use (<50 MB RAM), per ADL-0001.
- No user data silently left out: every large unselected directory is surfaced before packaging.
- One-click backup, and a restore that needs minimal manual intervention.

## Delivery Phases
1. Project initialization & infrastructure (Tauri v2 scaffold, IPC stubs). ✅
2. System scanning engine & AppData mapping (Registry scan, path dictionary, directory analyzer).
3. Selection UI & failsafe checklist; zstd packaging & manifest generation.
4. Post-format recovery (winget orchestration, blob unpacking).
