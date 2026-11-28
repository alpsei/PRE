# Decisions (short index; full text in docs/memory-bank/decisionLog.md)

## 2026-11-28 Step 6: wizard UI (ADL-0014)
- Decision: four-step wizard replaces the tabs; `--auto-restore` opens the window on Windows (`--headless` opts out), Linux stays headless (`--window` opts in).
- Why: a visible restore on first logon without a console; the Linux root service has no desktop and its script stays valid.
- Decision: Track B gets per-item Skip and Retry now (`Controls`); the to-do list is announced up front; the UUID rescue script rides on telemetry.
- Decision: the "partitioning stays manual" indicator is computed from the generated text, not a fixed badge.
- Decision: registry values are captured at backup time (`reg export`, per-app HKCU keys), filtered by the restore rules.
- Fixed: a parent of a rule root (Chrome `User Data`) was skipped as "no known equivalent"; now maps when leaf names match.
- Rejected: `tauri-plugin-dialog` for a folder picker (unapproved crate, reuse the tree + path field); bundled fonts (offline, system fonts instead); shipping the mock in the normal bundle.
- Known gaps: wizard never run against the real backend (rule); live build/result screens only visible with a running backend; no frontend test runner.

## 2026-11-28 Step 5: headless restore (ADL-0013)
- Decision: blake3 gate runs before any write/registry/EFI/package command; offline Track A then online Track B.
- Why: a damaged USB stick must be caught before touching the new system; missing network must not fail the restore.
- Rejected: restoring files and verifying lazily (partial writes); failing after N offline probes (user wanted indefinite polling).
- Decision: unattended restore never overwrites existing files; dry run never waits for the network.
- Decision: answer files are staged inside the bundle, then copied to the drive root only over files PRE generated.
- Rejected: `libc`/`winreg` APIs for chown/registry (not approved crates); `reg.exe` and `chown` via argument lists instead.
- Known gaps: Linux-only code and real Windows bindings are compile-checked only; npm build not run (no node_modules).
