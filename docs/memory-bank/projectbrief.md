# Project Brief: Post-Format Recovery Agent

## Overview
A lightweight, desktop-native post-format preparation and restoration system built with Tauri v2. It enables users to back up critical application configurations (VS Code, Brave, Discord, Git, etc.), custom system profiles, and user datasets into compressed binary blobs (`zstd`) on a safe partition, then seamlessly restores them after a fresh Windows installation via Winget auto-installation and automated AppData injection.

## Core Goals
- **Zero Configuration Loss:** Automatically identify and map AppData/LocalAppdata configuration paths for popular applications.
- **Fail-Safe User Data Selection:** Prevent accidental data loss (datasets, photos, documents) using tree-view scanning and smart size/warning indicators for unselected folders.
- **Lightweight & Fast:** Low RAM footprint and tiny installer size using Tauri v2 (Rust + WebView2).
- **Format-Safe Storage & Restoration:** Compress backups into `.bin` blobs managed via a structured `backup_manifest.json` for post-format agentic recovery.