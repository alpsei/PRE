# Agent Governance & Execution Rules

## Primary Operating Principles
1. **Always Read Memory Bank First:** Before executing any shell command or writing code, read `docs/memory-bank/activeContext.md` and `docs/memory-bank/systemPatterns.md`.
2. **Strict Architecture Boundary:** This project uses **Tauri v2 (Rust Backend + Web Frontend)**. 
   - Heavy operations (Registry scan, zstd compression, filesystem/disk operations, winget orchestration) MUST be implemented in Rust.
   - Frontend (Tailwind/HTML/TypeScript) is STRICTLY for UI, selection tree, and user interaction.
3. **No Unapproved Structural Changes:** Do not add third-party crates or npm packages outside the approved stack without explicit user confirmation.
4. **Failsafe Data Integrity:** User selection logic MUST highlight unselected directories with high file sizes or file counts to prevent accidental data loss.

## Memory Bank Maintenance
At the end of every feature addition, bug fix, or milestone:
- Update `docs/memory-bank/activeContext.md` with completed tasks and next steps.
- If an architectural decision was made, append an entry to `docs/memory-bank/decisionLog.md`.