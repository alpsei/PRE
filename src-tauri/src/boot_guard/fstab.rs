//! `/etc/fstab` handling for an ESP whose filesystem UUID changed (a reinstall reformatted it).
//!
//! Windows cannot mount ext4/btrfs roots, so besides patching an `fstab` we can reach directly,
//! [`rescue_script`] produces a `fix_fstab_uuid.sh` the user runs from the Linux side.
//!
//! **Scope is strict:** only a line whose device is `UUID=<old ESP uuid>` *and* whose mount point
//! is `/boot/efi` or whose type is `vfat` is changed. Root (`/`), `/home` and every other line
//! (including comments) are left byte for byte as they were.

use super::uuid::normalize_fat_uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineChange {
    /// 1-based.
    pub line: usize,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FstabOutcome {
    Updated,
    /// An ESP entry already carries the new UUID.
    AlreadyCurrent,
    /// No ESP entry referenced the old UUID (`PARTUUID=`/label entries are never rewritten).
    NoMatchingEntry,
}

#[derive(Debug, Clone)]
pub struct FstabPatch {
    pub text: String,
    pub changes: Vec<LineChange>,
    pub outcome: FstabOutcome,
}

enum Line {
    Untouched,
    AlreadyNew,
    Changed(String),
}

/// Rewrites the ESP entry from `old` to `new` (any accepted UUID spelling; written as `XXXX-XXXX`).
pub fn patch_fstab(text: &str, old: &str, new: &str) -> Result<FstabPatch, String> {
    let old = normalize_fat_uuid(old).ok_or_else(|| format!("{old:?} is not a FAT volume UUID"))?;
    let new = normalize_fat_uuid(new).ok_or_else(|| format!("{new:?} is not a FAT volume UUID"))?;
    if old == new {
        return Err("the old and new UUID are identical; there is nothing to change".into());
    }
    let (mut out, mut changes, mut saw_new) = (String::with_capacity(text.len()), Vec::new(), false);
    for (i, raw) in text.split_inclusive('\n').enumerate() {
        let body = raw.trim_end_matches(['\n', '\r']);
        let eol = &raw[body.len()..];
        match patch_line(body, &old, &new) {
            Line::Changed(after) => {
                changes.push(LineChange { line: i + 1, before: body.to_string(), after: after.clone() });
                out.push_str(&after);
            }
            Line::AlreadyNew => {
                saw_new = true;
                out.push_str(body);
            }
            Line::Untouched => out.push_str(body),
        }
        out.push_str(eol);
    }
    let outcome = if !changes.is_empty() {
        FstabOutcome::Updated
    } else if saw_new {
        FstabOutcome::AlreadyCurrent
    } else {
        FstabOutcome::NoMatchingEntry
    };
    Ok(FstabPatch { text: out, changes, outcome })
}

fn patch_line(body: &str, old: &str, new: &str) -> Line {
    let trimmed = body.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Line::Untouched;
    }
    let mut fields = trimmed.split_whitespace();
    let (Some(device), Some(mount), Some(fstype)) = (fields.next(), fields.next(), fields.next()) else {
        return Line::Untouched;
    };
    let Some(value) = device.strip_prefix("UUID=") else {
        return Line::Untouched;
    };
    // ext4/btrfs/xfs GUIDs do not normalize as FAT serials, so they are never candidates.
    let Some(found) = normalize_fat_uuid(value) else {
        return Line::Untouched;
    };
    if mount == "/" || mount == "/home" {
        return Line::Untouched;
    }
    if !(mount == "/boot/efi" || fstype.eq_ignore_ascii_case("vfat")) {
        return Line::Untouched;
    }
    if found == new {
        return Line::AlreadyNew;
    }
    if found != old {
        return Line::Untouched;
    }
    let quote = if value.starts_with('"') { "\"" } else { "" };
    let indent = &body[..body.len() - trimmed.len()];
    Line::Changed(format!("{indent}UUID={quote}{new}{quote}{}", &trimmed[device.len()..]))
}

/// Summary line for UI/report: what a patch would do.
pub fn describe(patch: &FstabPatch) -> String {
    match patch.outcome {
        FstabOutcome::Updated => format!("{} fstab line(s) updated (ESP entry only)", patch.changes.len()),
        FstabOutcome::AlreadyCurrent => "fstab already uses the new ESP UUID".into(),
        FstabOutcome::NoMatchingEntry => "fstab has no ESP entry for the old UUID; nothing changed".into(),
    }
}

/// True if `uuid` appears (case-insensitively) as an ESP-style entry in `fstab`, used by tests.
#[cfg(test)]
fn has_esp_uuid(fstab: &str, uuid: &str) -> bool {
    fstab.lines().any(|l| {
        let mut f = l.split_whitespace();
        matches!((f.next(), f.next()), (Some(d), Some(m)) if m == "/boot/efi" && d.strip_prefix("UUID=").is_some_and(|v| super::uuid::same_fat_uuid(v, uuid)))
    })
}

/// A POSIX `sh` script that applies the same ESP-only change on the Linux side.
/// The UUIDs are validated and normalized first, so nothing else can reach the shell.
pub fn rescue_script(old: &str, new: &str) -> Result<String, String> {
    let old = normalize_fat_uuid(old).ok_or_else(|| format!("{old:?} is not a FAT volume UUID"))?;
    let new = normalize_fat_uuid(new).ok_or_else(|| format!("{new:?} is not a FAT volume UUID"))?;
    if old == new {
        return Err("the old and new UUID are identical; no script is needed".into());
    }
    Ok(format!(
        r##"#!/bin/sh
# Generated by PRE (Post-format Recovery Engine), boot_guard.
#
# After the Windows reinstall the EFI System Partition has a new filesystem UUID:
#     old: {old}
#     new: {new}
# A Linux install that still mounts the ESP by the old UUID drops to emergency mode (dracut / systemd).
# This script changes ONLY the ESP entry of /etc/fstab (mount point /boot/efi, or a vfat entry that
# carries the old UUID). The root (/) and /home lines are not touched.
#
# Run it as root on the Linux system (or from a live USB after mounting the root filesystem and
# passing its fstab path as the first argument):
#     sudo sh fix_fstab_uuid.sh [/path/to/fstab]
# Needs GNU sed (every mainstream distribution has it).
set -eu

FSTAB="${{1:-/etc/fstab}}"

if [ "$(id -u)" -ne 0 ]; then
    echo "Please run as root: sudo sh $0 [fstab]" >&2
    exit 1
fi
if [ ! -f "$FSTAB" ]; then
    echo "$FSTAB not found" >&2
    exit 1
fi
if ! grep -qiE '^[[:space:]]*UUID="?{old}"?[[:space:]]' "$FSTAB"; then
    if grep -qiE '^[[:space:]]*UUID="?{new}"?[[:space:]]' "$FSTAB"; then
        echo "$FSTAB already uses {new}; nothing to do."
        exit 0
    fi
    echo "$FSTAB has no entry with UUID {old}; nothing was changed." >&2
    exit 2
fi

cp -p "$FSTAB" "$FSTAB.pre-pre.bak"
echo "Backup written to $FSTAB.pre-pre.bak"

# ESP mounted at /boot/efi
sed -i -E '/^[[:space:]]*UUID="?{old}"?[[:space:]]+\/boot\/efi[[:space:]]/I s/UUID="?{old}"?/UUID={new}/I' "$FSTAB"
# ESP mounted elsewhere (for example /efi): vfat entries with the old UUID
sed -i -E '/^[[:space:]]*UUID="?{old}"?[[:space:]]+[^[:space:]]+[[:space:]]+vfat[[:space:]]/I s/UUID="?{old}"?/UUID={new}/I' "$FSTAB"

if grep -qiE '^[[:space:]]*UUID="?{new}"?[[:space:]]' "$FSTAB"; then
    echo "Updated: ESP is now mounted by UUID={new}."
    echo "Run 'systemctl daemon-reload' (systemd) and reboot to confirm."
else
    echo "No ESP line was updated (the entry may not be an ESP/vfat line). Restoring the backup." >&2
    cp -p "$FSTAB.pre-pre.bak" "$FSTAB"
    exit 3
fi
"##
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FSTAB: &str = "# /etc/fstab\n\
UUID=3f2504e0-4f89-11d3-9a0c-0305e82c3301 /               ext4    errors=remount-ro 0 1\n\
UUID=9c858901-8a57-4791-81fe-4c455b099bc9 /home           btrfs   subvol=@home 0 2\n\
# old ESP: UUID=ABCD-1234 /boot/efi vfat umask=0077 0 1\n\
UUID=ABCD-1234  /boot/efi       vfat    umask=0077      0       1\n\
UUID=7a8b-9c0d /mnt/stick vfat defaults 0 0\n\
UUID=5e5f4a4a-4f12-4e2b-9d1c-111111111111 none swap sw 0 0\n\
PARTUUID=abcd1234-01 /data ntfs defaults 0 0\n";

    #[test]
    fn only_the_esp_line_changes_and_everything_else_is_byte_identical() {
        let patch = patch_fstab(FSTAB, "abcd-1234", "1234-ABCD").unwrap();
        assert_eq!(patch.outcome, FstabOutcome::Updated);
        assert_eq!(patch.changes.len(), 1);
        assert_eq!(patch.changes[0].line, 5);
        assert_eq!(patch.changes[0].after, "UUID=1234-ABCD  /boot/efi       vfat    umask=0077      0       1");

        let before: Vec<&str> = FSTAB.lines().collect();
        let after: Vec<&str> = patch.text.lines().collect();
        assert_eq!(before.len(), after.len());
        for (i, (b, a)) in before.iter().zip(&after).enumerate() {
            if i == 4 { assert_ne!(b, a) } else { assert_eq!(b, a, "line {} must not change", i + 1) }
        }
        // Root, /home, the comment that mentions the old UUID, another vfat disk and PARTUUID stay.
        assert!(patch.text.contains("/               ext4") && patch.text.contains("/home           btrfs"));
        assert!(patch.text.contains("# old ESP: UUID=ABCD-1234"));
        assert!(has_esp_uuid(&patch.text, "1234-abcd") && !has_esp_uuid(&patch.text, "abcd-1234"));
    }

    #[test]
    fn matching_ignores_case_and_quotes_and_keeps_them() {
        let text = "UUID=\"abcd-1234\" /boot/efi vfat defaults 0 2\n";
        let patch = patch_fstab(text, "ABCD1234", "0x1234ABCD").unwrap();
        assert_eq!(patch.text, "UUID=\"1234-ABCD\" /boot/efi vfat defaults 0 2\n");
    }

    #[test]
    fn vfat_esp_mounted_elsewhere_is_updated_too() {
        let text = "UUID=ABCD-1234 /efi vfat umask=0077 0 2\n";
        let patch = patch_fstab(text, "ABCD-1234", "1111-2222").unwrap();
        assert_eq!(patch.outcome, FstabOutcome::Updated);
        assert!(patch.text.starts_with("UUID=1111-2222 /efi"));
    }

    #[test]
    fn a_non_esp_line_with_the_old_uuid_is_never_rewritten() {
        // A (corrupt or hand-made) root line must stay put even if it carries the same string.
        let text = "UUID=ABCD-1234 / ext4 defaults 0 1\nUUID=ABCD-1234 /home ext4 defaults 0 2\nUUID=ABCD-1234 /data ntfs defaults 0 0\n";
        let patch = patch_fstab(text, "ABCD-1234", "1111-2222").unwrap();
        assert_eq!(patch.outcome, FstabOutcome::NoMatchingEntry);
        assert_eq!(patch.text, text);
        // And a vfat line mounted at / or /home is still protected.
        let text = "UUID=ABCD-1234 / vfat defaults 0 1\nUUID=ABCD-1234 /home vfat defaults 0 2\n";
        assert_eq!(patch_fstab(text, "ABCD-1234", "1111-2222").unwrap().text, text);
    }

    #[test]
    fn crlf_line_endings_and_missing_final_newline_survive() {
        let text = "UUID=ABCD-1234 /boot/efi vfat defaults 0 2\r\nUUID=3f2504e0-4f89-11d3-9a0c-0305e82c3301 / ext4 defaults 0 1";
        let patch = patch_fstab(text, "ABCD-1234", "1111-2222").unwrap();
        assert_eq!(patch.text, "UUID=1111-2222 /boot/efi vfat defaults 0 2\r\nUUID=3f2504e0-4f89-11d3-9a0c-0305e82c3301 / ext4 defaults 0 1");
    }

    #[test]
    fn already_current_and_missing_entries_are_reported_distinctly() {
        let done = patch_fstab("UUID=1111-2222 /boot/efi vfat defaults 0 2\n", "ABCD-1234", "1111-2222").unwrap();
        assert_eq!(done.outcome, FstabOutcome::AlreadyCurrent);
        let none = patch_fstab("UUID=9999-8888 /boot/efi vfat defaults 0 2\n", "ABCD-1234", "1111-2222").unwrap();
        assert_eq!(none.outcome, FstabOutcome::NoMatchingEntry);
        assert!(describe(&none).contains("nothing changed"));
    }

    #[test]
    fn invalid_or_identical_uuids_are_errors() {
        assert!(patch_fstab(FSTAB, "nope", "1111-2222").is_err());
        assert!(patch_fstab(FSTAB, "ABCD-1234", "abcd1234").is_err());
        assert!(rescue_script("ABCD-1234", "ABCD-1234").is_err());
    }

    #[test]
    fn rescue_script_carries_the_exact_sed_commands() {
        let sh = rescue_script("abcd-1234", "0x1234abcd").unwrap();
        assert!(sh.starts_with("#!/bin/sh\n"));
        assert!(!sh.contains('\r'), "must use LF endings");
        assert!(sh.contains(r#"sed -i -E '/^[[:space:]]*UUID="?ABCD-1234"?[[:space:]]+\/boot\/efi[[:space:]]/I s/UUID="?ABCD-1234"?/UUID=1234-ABCD/I' "$FSTAB""#), "{sh}");
        assert!(sh.contains(r#"vfat[[:space:]]/I s/UUID="?ABCD-1234"?/UUID=1234-ABCD/I' "$FSTAB""#));
        assert!(sh.contains("old: ABCD-1234") && sh.contains("new: 1234-ABCD"));
        // Backup first, root/home are called out as untouched, and the script can undo itself.
        assert!(sh.contains(r#"cp -p "$FSTAB" "$FSTAB.pre-pre.bak""#) && sh.contains("root (/) and /home"));
        assert!(sh.find("pre-pre.bak").unwrap() < sh.find("sed -i").unwrap());
        // Shell braces from the format string were un-doubled.
        assert!(sh.contains(r#"FSTAB="${1:-/etc/fstab}""#) && !sh.contains("{{") && !sh.contains("}}"));
    }

    #[test]
    fn nothing_but_validated_uuids_reaches_the_script() {
        for evil in ["ABCD-1234'; rm -rf / #", "$(reboot)", "ABCD-1234\n; id", "`id`"] {
            assert!(rescue_script(evil, "1111-2222").is_err(), "{evil:?}");
            assert!(rescue_script("1111-2222", evil).is_err(), "{evil:?}");
        }
    }
}
