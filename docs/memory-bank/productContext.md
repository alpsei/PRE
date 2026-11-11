# Product Context & UX Vision

## Target User Pain Point
Reinstalling Windows requires hours of manually downloading software, setting up preferences, configuring extensions, and hunting down forgotten custom datasets or pictures. Existing profile backup tools are static, heavy, or unintuitive.

## User Experience Principles
1. **Interactive Guided Interview (GUI):** A clean dashboard presenting two primary tabs:
   - *Applications & Profiles:* Checkbox selection for auto-detected installed apps (VS Code, Brave, etc.).
   - *User Data & Storage Tree:* File system navigation showing folder sizes, with yellow warning badges on large unselected directories.
2. **One-Click Backup Packaging:** Automatic target partition validation and `zstd` compression with minimal manual intervention.
3. **Seamless Post-Format Recovery:** After OS installation, running the agent with `backup_manifest.json` triggers silent winget installs and transparent binary unpacking to exact original AppData/LocalAppData locations.