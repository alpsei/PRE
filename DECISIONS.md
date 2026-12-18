# Decisions (short index; full text in docs/memory-bank/decisionLog.md)

## 2026-12-20 Local lightweight agent (ADL-0017)
- Decision: OpenAI-compatible client (`agent/`) behind a trait, over a hand-written plain-HTTP client (no new crate); loopback only unless `allow_remote`; six read-only whitelisted tools; every path through `safety_guard`.
- Decision: the model only proposes. Step 1 applies ticked entries on click; step 4 lists fixes as advice. Loop capped at 6 model calls; broken tool JSON is fed back as an error.
- Why: help choosing backups and explaining failed installs without giving a small model any power over the machine.
- Not verified: a real model, `https://` servers (unsupported by design), a Linux build.

## 2026-12-19 Linux compatibility (ADL-0016)
- Decision: `platform/` trait with cfg-selected Windows and Linux bindings; parsers (apt, pacman, flatpak, snap, /proc/mounts, df) are portable and tested with mock output.
- Decision: `safety_guard` refuses fstab, /boot (incl. efi), grub defaults, crypttab, /sys, /proc, /dev after `..` and symlink resolution; used on restore targets and backup sources, the boot guard is exempt.
- Decision: Linux packages restore through their own manager; a missing manager sends the app to the manual list. New `scan` / `backup` / `restore` commands.
- Why: Linux could only restore; now it can scan, back up and refuse dangerous paths.
- Not verified: a native Linux build and all real host commands.

## 2026-12-18 Install fallback chain (ADL-0015)
- Decision: winget -> scoop -> chocolatey -> recorded direct download; first success wins, every attempt is reported; NotFound is never retried.
- Decision: new optional manifest fields (`install_source`, `scoop_id`, `choco_id`, `direct_url`, `silent_args`, `portable_path`); manifest stays 2.0 and old ones read unchanged.
- Decision: Scoop is installed only with the person's opt-in; Chocolatey only if already present; portable apps ride the existing zstd custom-path flow.
- Why: apps outside winget were only names on a list; now they are installed, packed, or listed under "Needs manual installation".
- Note: moved on without understanding (quiz skipped by the user on 2026-12-18; two of three answers were off: env-var passing is for injection safety, scoop ids are not translated to Linux).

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
