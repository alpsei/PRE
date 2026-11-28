//! Linux unattended-install files that sit next to `\PRE_RECOVERY\` on the installation USB:
//! `autoinstall.yaml` (Ubuntu, cloud-init `#cloud-config` with an `autoinstall:` key) and `ks.cfg`
//! (Fedora Kickstart).
//!
//! **Partition safety (same rule as `autounattend.xml`):** neither file contains any storage
//! directive. Ubuntu lists `storage` (and `identity`) under `interactive-sections`, so the
//! installer asks where to install; without that entry, subiquity would apply a default layout
//! that wipes a disk. Kickstart omits `autopart`, `clearpart`, `part`, `volgroup`, `logvol`,
//! `zerombr`, `bootloader` and friends, so Anaconda opens its Installation Destination screen.
//! Unit tests enforce both.
//!
//! **After the install** a first-boot service runs `pre-first-boot.sh`: it finds the user who
//! was just created, locates a mounted (or read-only mountable) removable partition holding
//! `PRE_RECOVERY\manifest.json`, copies the Linux `PRE` binary out of the bundle and runs
//! `PRE --auto-restore --bundle <dir> --target-user <name> [--dry-run]`.
//!
//! Use `autoinstall.yaml` as `user-data` (plus an empty `meta-data`) on a volume labelled `CIDATA`,
//! or as the installer's autoinstall file; `ks.cfg` via `inst.ks=`.

use std::path::{Path, PathBuf};

use crate::boot_guard::snapshot::write_bytes_atomic;

pub const AUTOINSTALL_FILE: &str = "autoinstall.yaml";
pub const KICKSTART_FILE: &str = "ks.cfg";
const SCRIPT_PATH: &str = "/usr/local/sbin/pre-first-boot.sh";
const UNIT_PATH: &str = "/etc/systemd/system/pre-first-boot.service";
const UNIT_NAME: &str = "pre-first-boot.service";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxExportOptions {
    /// e.g. `en_US.UTF-8`.
    pub locale: String,
    /// X keyboard layout, e.g. `us`, `tr`.
    pub keyboard: String,
    /// e.g. `UTC`, `Europe/Istanbul`.
    pub timezone: String,
    /// Run the restore as a rehearsal (`--dry-run`).
    pub dry_run: bool,
}

impl Default for LinuxExportOptions {
    fn default() -> Self {
        LinuxExportOptions { locale: "en_US.UTF-8".into(), keyboard: "us".into(), timezone: "UTC".into(), dry_run: false }
    }
}

fn check(name: &str, value: &str, extra: &[char]) -> Result<(), String> {
    let ok = !value.is_empty() && value.len() <= 64 && value.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(&c));
    if ok { Ok(()) } else { Err(format!("invalid {name}: {value:?}")) }
}

impl LinuxExportOptions {
    fn validate(&self) -> Result<(), String> {
        check("locale", &self.locale, &['_', '.', '-', '@'])?;
        check("keyboard layout", &self.keyboard, &['_', '-'])?;
        check("time zone", &self.timezone, &['_', '-', '/', '+'])
    }
}

const FIRST_BOOT_SCRIPT: &str = r##"#!/bin/sh
# Installed by PRE (Post-format Recovery Engine).
# Finds the \PRE_RECOVERY\ bundle on the installation USB stick and runs
# "PRE --auto-restore" for the user who just installed this system.
# It only mounts removable partitions read-only to look for the bundle. It never formats,
# repartitions or writes to any disk except its own log and state files.

LOG=/var/log/pre-first-boot.log
STATE=/var/lib/pre-first-boot
WORK=/var/tmp/pre-restore
MAX_ATTEMPTS=60
exec >>"$LOG" 2>&1
echo "== $(date) PRE first boot"

if [ -e "$STATE/done" ]; then echo "already completed"; exit 0; fi
mkdir -p "$STATE" "$WORK"
n=$(cat "$STATE/attempts" 2>/dev/null || echo 0)
n=$((n + 1))
echo "$n" > "$STATE/attempts"
if [ "$n" -gt "$MAX_ATTEMPTS" ]; then echo "giving up after $MAX_ATTEMPTS attempts"; exit 0; fi

PROBED=""
cleanup() {
    for m in $PROBED; do
        umount "$m" 2>/dev/null && rmdir "$m" 2>/dev/null
    done
}
trap cleanup EXIT

# 1. The person who just installed Linux: the first regular account.
PRE_USER=$(awk -F: '$3 >= 1000 && $3 < 60000 && $7 !~ /(nologin|false)$/ { print $1; exit }' /etc/passwd)
if [ -z "$PRE_USER" ]; then echo "no regular user account yet; will retry"; exit 1; fi

# 2. The bundle: already mounted by the desktop, or on a removable partition we can mount read-only.
find_mounted() {
    for d in /media/*/PRE_RECOVERY /media/*/*/PRE_RECOVERY /run/media/*/PRE_RECOVERY /run/media/*/*/PRE_RECOVERY /mnt/*/PRE_RECOVERY; do
        if [ -f "$d/manifest.json" ]; then echo "$d"; return 0; fi
    done
    return 1
}
BUNDLE=$(find_mounted)
if [ -z "$BUNDLE" ]; then
    LIST="$WORK/candidates"
    lsblk -rno PATH,HOTPLUG,FSTYPE,MOUNTPOINT 2>/dev/null | awk 'NF == 3 && $2 == 1 && $3 ~ /^(vfat|exfat|ntfs|ntfs3|ext4|btrfs|iso9660|udf)$/ { print $1 }' > "$LIST"
    i=0
    while read -r dev; do
        i=$((i + 1))
        mp="/mnt/pre-probe-$i"
        mkdir -p "$mp"
        if mount -o ro,nodev,nosuid,noexec "$dev" "$mp" 2>/dev/null; then
            if [ -f "$mp/PRE_RECOVERY/manifest.json" ]; then
                BUNDLE="$mp/PRE_RECOVERY"
                PROBED="$mp"
                break
            fi
            umount "$mp" 2>/dev/null
        fi
        rmdir "$mp" 2>/dev/null
    done < "$LIST"
fi
if [ -z "$BUNDLE" ]; then echo "no PRE_RECOVERY bundle found yet; will retry"; exit 1; fi

# 3. The Linux binary from the bundle (copied out: the stick may be FAT and mounted noexec).
BIN=""
for cand in "$BUNDLE/PRE" "$BUNDLE/PRE.AppImage"; do
    if [ -f "$cand" ]; then
        BIN="$WORK/PRE"
        cp "$cand" "$BIN" && chmod 0755 "$BIN"
        break
    fi
done
if [ -z "$BIN" ] || [ ! -x "$BIN" ]; then
    echo "no Linux PRE binary (PRE or PRE.AppImage) in $BUNDLE; nothing to run"
    echo "no-linux-binary" > "$STATE/done"
    exit 0
fi

echo "using $BUNDLE for user $PRE_USER"
"$BIN" --auto-restore --bundle "$BUNDLE" --target-user "$PRE_USER" @PRE_EXTRA_ARGS@
rc=$?
echo "PRE exited with status $rc"
if [ "$rc" -eq 0 ]; then
    @MARK_DONE@
fi
exit "$rc"
"##;

/// The first-boot script, shared by both exports.
pub fn first_boot_script(dry_run: bool) -> String {
    let (args, done) = if dry_run {
        ("--dry-run", "echo \"dry run finished; not marking the restore as done\"")
    } else {
        ("", "touch \"$STATE/done\"")
    };
    FIRST_BOOT_SCRIPT.replace("@PRE_EXTRA_ARGS@", args).replace("@MARK_DONE@", done)
}

const SYSTEMD_UNIT: &str = "[Unit]
Description=PRE post-install restore (runs the PRE_RECOVERY bundle from the USB stick)
After=local-fs.target network-online.target
Wants=network-online.target
ConditionPathExists=!/var/lib/pre-first-boot/done
StartLimitIntervalSec=0

[Service]
Type=oneshot
ExecStart=/usr/local/sbin/pre-first-boot.sh
Restart=on-failure
RestartSec=30
TimeoutStartSec=0

[Install]
WantedBy=multi-user.target
";

fn indent(text: &str, spaces: usize) -> String {
    let pad = " ".repeat(spaces);
    text.lines().map(|l| if l.is_empty() { String::new() } else { format!("{pad}{l}") }).collect::<Vec<_>>().join("\n")
}

/// Ubuntu `autoinstall.yaml` (cloud-config form). Storage and identity stay interactive.
pub fn autoinstall_yaml(opts: &LinuxExportOptions) -> Result<String, String> {
    opts.validate()?;
    let script = indent(&first_boot_script(opts.dry_run), 10);
    let unit = indent(SYSTEMD_UNIT, 10);
    Ok(format!(
        r#"#cloud-config
# Generated by PRE (Post-format Recovery Engine).
# Disk selection is intentionally left to you: the installer asks where to install, so
# partitions of other operating systems are never touched.
autoinstall:
  version: 1
  interactive-sections:
    - storage
    - identity
  locale: "{locale}"
  keyboard:
    layout: "{keyboard}"
  timezone: "{timezone}"
  user-data:
    write_files:
      - path: {SCRIPT_PATH}
        permissions: '0755'
        content: |
{script}
      - path: {UNIT_PATH}
        permissions: '0644'
        content: |
{unit}
    runcmd:
      - [ systemctl, daemon-reload ]
      - [ systemctl, enable, {UNIT_NAME} ]
      - [ systemctl, start, --no-block, {UNIT_NAME} ]
"#,
        locale = opts.locale,
        keyboard = opts.keyboard,
        timezone = opts.timezone,
    ))
}

/// Fedora `ks.cfg`. No storage commands, so Anaconda shows the Installation Destination screen.
pub fn kickstart(opts: &LinuxExportOptions) -> Result<String, String> {
    opts.validate()?;
    let script = first_boot_script(opts.dry_run);
    Ok(format!(
        r#"# Generated by PRE (Post-format Recovery Engine).
# Disk selection is intentionally left to you: this file has no storage commands, so the
# installer opens its Installation Destination screen and partitions of other operating
# systems are never touched. The user account is created on screen as well.
graphical
lang {locale}
keyboard --vckeymap={keyboard} --xlayouts='{keyboard}'
timezone {timezone} --utc
firstboot --enable

%post --log=/root/pre-ks-post.log
cat > {SCRIPT_PATH} <<'PRE_SCRIPT_EOF'
{script}PRE_SCRIPT_EOF
chmod 0755 {SCRIPT_PATH}
cat > {UNIT_PATH} <<'PRE_UNIT_EOF'
{SYSTEMD_UNIT}PRE_UNIT_EOF
chmod 0644 {UNIT_PATH}
restorecon {SCRIPT_PATH} {UNIT_PATH} 2>/dev/null || true
systemctl enable {UNIT_NAME}
%end
"#,
        locale = opts.locale,
        keyboard = opts.keyboard,
        timezone = opts.timezone,
    ))
}

fn write(root: &Path, name: &str, text: &str) -> Result<PathBuf, String> {
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    let path = root.join(name);
    write_bytes_atomic(&path, text.as_bytes()).map_err(|e| format!("cannot write {name} to {}: {e}", root.display()))?;
    Ok(path)
}

/// Writes `autoinstall.yaml` into `root` (next to `\PRE_RECOVERY\` on the USB).
pub fn write_autoinstall(root: &Path, opts: &LinuxExportOptions) -> Result<PathBuf, String> {
    write(root, AUTOINSTALL_FILE, &autoinstall_yaml(opts)?)
}

/// Writes `ks.cfg` into `root`.
pub fn write_kickstart(root: &Path, opts: &LinuxExportOptions) -> Result<PathBuf, String> {
    write(root, KICKSTART_FILE, &kickstart(opts)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dry() -> LinuxExportOptions {
        LinuxExportOptions { dry_run: true, ..Default::default() }
    }

    /// Lines that are not comments or blank.
    fn active(text: &str) -> Vec<&str> {
        text.lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#')).collect()
    }

    // ---- Partition safety --------------------------------------------------------

    #[test]
    fn autoinstall_has_no_storage_directive_and_keeps_storage_interactive() {
        let yaml = autoinstall_yaml(&LinuxExportOptions::default()).unwrap();
        let lines = active(&yaml);
        // The one place "storage" may appear: the interactive-sections list.
        assert!(lines.iter().any(|l| l.trim() == "- storage"), "storage must be interactive");
        assert!(lines.iter().any(|l| l.trim() == "interactive-sections:"));
        // No key that configures storage, partitions or disks.
        for l in &lines {
            let t = l.trim_start();
            for forbidden in ["storage:", "layout:\n", "wipe:", "preserve:", "ptable:", "grub_device:", "match:", "type: disk", "type: partition", "type: format", "type: lvm", "name: lvm", "name: direct", "name: zfs", "fstype:", "mount:"] {
                // `keyboard.layout` is the only allowed `layout:` and has a value on the same line.
                assert!(!t.starts_with(forbidden.trim_end_matches('\n')) || forbidden == "layout:\n", "{t:?} matches {forbidden:?}");
            }
        }
        assert!(!lines.iter().any(|l| l.trim_start() == "layout:"), "a bare `layout:` would be a storage layout");
        assert!(!lines.iter().any(|l| l.trim_start().starts_with("storage")), "no storage key at all");
        for word in ["wipe", "mkfs", "parted", "wipefs", "sgdisk", "sfdisk", "fdisk", "blkdiscard", "mkswap"] {
            assert!(!yaml.contains(word), "autoinstall.yaml must not mention {word}");
        }
    }

    #[test]
    fn kickstart_has_no_storage_or_bootloader_commands() {
        let ks = kickstart(&LinuxExportOptions::default()).unwrap();
        let before_post = ks.split("%post").next().unwrap();
        for l in active(before_post) {
            let cmd = l.split_whitespace().next().unwrap();
            for forbidden in ["autopart", "clearpart", "part", "partition", "volgroup", "logvol", "raid", "zerombr", "ignoredisk", "bootloader", "reqpart", "btrfs", "mount", "rootpw", "user", "cdrom", "harddrive", "install", "reboot", "poweroff", "halt", "shutdown"] {
                assert_ne!(cmd, forbidden, "ks.cfg must not contain `{forbidden}`");
            }
        }
        // The installer therefore asks for the disk, and for the account.
        assert!(active(before_post).contains(&"graphical") && active(before_post).contains(&"firstboot --enable"));
        for word in ["wipe", "mkfs", "wipefs", "sgdisk", "sfdisk", "fdisk", "blkdiscard", "mkswap"] {
            assert!(!ks.contains(word), "ks.cfg must not mention {word}");
        }
    }

    #[test]
    fn the_first_boot_script_never_formats_partitions_or_writes_disks() {
        for dry_run in [false, true] {
            let sh = first_boot_script(dry_run);
            for forbidden in ["mkfs", "wipefs", "parted", "fdisk", "sgdisk", "sfdisk", "mkswap", "shred", "blkdiscard", " dd ", "rm -rf /", "mount -o rw", "mount -rw", "--erase", "--format"] {
                assert!(!sh.contains(forbidden), "script contains {forbidden:?}");
            }
            // The only mount is read-only, no-exec, no-device.
            let mounts: Vec<&str> = sh.lines().filter(|l| l.contains("mount -o")).collect();
            assert_eq!(mounts.len(), 1, "{mounts:?}");
            assert!(mounts[0].contains("mount -o ro,nodev,nosuid,noexec"), "{}", mounts[0]);
            // Only removable (HOTPLUG=1) partitions are ever probed.
            assert!(sh.contains("$2 == 1"));
        }
    }

    // ---- Post-install restore ------------------------------------------------------

    #[test]
    fn first_boot_script_locates_the_bundle_and_runs_pre_with_auto_restore() {
        let sh = first_boot_script(false);
        assert!(sh.starts_with("#!/bin/sh\n"));
        assert!(sh.contains("PRE_RECOVERY") && sh.contains("manifest.json"));
        assert!(sh.contains("/run/media/*/PRE_RECOVERY") && sh.contains("/media/*/PRE_RECOVERY"));
        assert!(sh.contains(r#""$BIN" --auto-restore --bundle "$BUNDLE" --target-user "$PRE_USER""#), "{sh}");
        assert!(!sh.contains("--dry-run") && !sh.contains('@'));
        assert!(sh.contains(r#"touch "$STATE/done""#));
        // The Linux binary is `PRE` (or an AppImage), never the Windows exe.
        assert!(sh.contains("PRE.AppImage") && !sh.contains("PRE.exe"));
        assert!(!sh.contains('\r'));

        let dry = first_boot_script(true);
        assert!(dry.contains(r#"--target-user "$PRE_USER" --dry-run"#), "{dry}");
        assert!(!dry.contains(r#"touch "$STATE/done""#), "a rehearsal must not mark the restore as done");
        assert!(!dry.contains('@'));
    }

    #[test]
    fn autoinstall_runs_the_script_through_cloud_init_after_install() {
        let yaml = autoinstall_yaml(&LinuxExportOptions::default()).unwrap();
        assert!(yaml.starts_with("#cloud-config\n"));
        assert!(yaml.contains("autoinstall:\n  version: 1\n"));
        assert!(yaml.contains("    runcmd:\n"));
        assert!(yaml.contains("[ systemctl, enable, pre-first-boot.service ]"));
        assert!(yaml.contains("[ systemctl, start, --no-block, pre-first-boot.service ]"));
        assert!(yaml.contains("path: /usr/local/sbin/pre-first-boot.sh") && yaml.contains("permissions: '0755'"));
        assert!(yaml.contains("--auto-restore") && yaml.contains("PRE_RECOVERY") && !yaml.contains("--dry-run"));
        assert!(yaml.contains(r#"locale: "en_US.UTF-8""#) && yaml.contains(r#"layout: "us""#) && yaml.contains(r#"timezone: "UTC""#));
        assert!(autoinstall_yaml(&dry()).unwrap().contains("--target-user \"$PRE_USER\" --dry-run"));
    }

    #[test]
    fn autoinstall_embeds_the_script_and_unit_verbatim_with_consistent_indentation() {
        let yaml = autoinstall_yaml(&LinuxExportOptions::default()).unwrap();
        assert!(!yaml.contains('\t'), "YAML forbids tabs");
        // Every non-empty script line is present with exactly ten spaces of indentation.
        for l in first_boot_script(false).lines().filter(|l| !l.is_empty()) {
            assert!(yaml.contains(&format!("\n          {l}\n")) || yaml.contains(&format!("\n          {l}")), "missing: {l}");
        }
        // Block scalars start at the key's child indentation, with nothing mis-indented below them.
        let in_block: Vec<&str> = yaml.lines().skip_while(|l| !l.contains("content: |")).collect();
        for l in in_block.iter().filter(|l| !l.trim().is_empty()) {
            assert!(l.starts_with("          ") || l.starts_with("      - ") || l.starts_with("    ") || l.starts_with("      "), "odd indentation: {l:?}");
        }
        assert!(yaml.ends_with('\n'));
    }

    #[test]
    fn kickstart_installs_the_script_and_enables_the_service_in_post() {
        let ks = kickstart(&LinuxExportOptions::default()).unwrap();
        let post = ks.split("%post").nth(1).unwrap();
        assert!(post.starts_with(" --log=/root/pre-ks-post.log\n") && post.trim_end().ends_with("%end"));
        assert!(post.contains("cat > /usr/local/sbin/pre-first-boot.sh <<'PRE_SCRIPT_EOF'"));
        assert!(post.contains("\nPRE_SCRIPT_EOF\n") && post.contains("\nPRE_UNIT_EOF\n"));
        assert!(post.contains("systemctl enable pre-first-boot.service"));
        assert!(post.contains("PRE_RECOVERY") && post.contains("--auto-restore"));
        // The heredoc bodies must not contain their own terminators or the kickstart section end.
        let script = first_boot_script(false);
        assert!(!script.contains("PRE_SCRIPT_EOF") && !SYSTEMD_UNIT.contains("PRE_UNIT_EOF"));
        assert!(!script.lines().any(|l| l.trim_start().starts_with('%')));
        assert_eq!(ks.matches("%end").count(), 1);
        assert!(kickstart(&dry()).unwrap().contains("--dry-run"));
        assert!(ks.contains("keyboard --vckeymap=us --xlayouts='us'") && ks.contains("lang en_US.UTF-8") && ks.contains("timezone UTC --utc"));
        // No credentials in either file.
        for text in [&ks, &autoinstall_yaml(&LinuxExportOptions::default()).unwrap()] {
            assert!(!text.to_lowercase().contains("password") && !text.contains("passwd:"));
        }
    }

    #[test]
    fn the_systemd_unit_retries_until_a_user_and_the_bundle_exist() {
        assert!(SYSTEMD_UNIT.contains("Type=oneshot") && SYSTEMD_UNIT.contains("Restart=on-failure"));
        assert!(SYSTEMD_UNIT.contains("ConditionPathExists=!/var/lib/pre-first-boot/done"));
        assert!(SYSTEMD_UNIT.contains("TimeoutStartSec=0") && SYSTEMD_UNIT.contains("WantedBy=multi-user.target"));
        // The script gives up after a bounded number of attempts so a missing USB cannot loop forever.
        assert!(first_boot_script(false).contains("MAX_ATTEMPTS=60"));
    }

    // ---- Options and files -----------------------------------------------------------

    #[test]
    fn options_are_validated_before_they_reach_the_files() {
        for bad in [
            LinuxExportOptions { locale: "en_US.UTF-8\nruncmd: [x]".into(), ..Default::default() },
            LinuxExportOptions { keyboard: "us' --foo".into(), ..Default::default() },
            LinuxExportOptions { timezone: "UTC\"; reboot".into(), ..Default::default() },
            LinuxExportOptions { timezone: "".into(), ..Default::default() },
        ] {
            assert!(autoinstall_yaml(&bad).is_err() && kickstart(&bad).is_err(), "{bad:?}");
        }
        let tr = LinuxExportOptions { locale: "tr_TR.UTF-8".into(), keyboard: "tr".into(), timezone: "Europe/Istanbul".into(), dry_run: false };
        assert!(autoinstall_yaml(&tr).unwrap().contains(r#"timezone: "Europe/Istanbul""#));
        assert!(kickstart(&tr).unwrap().contains("timezone Europe/Istanbul --utc"));
    }

    #[test]
    fn files_are_written_atomically_to_the_usb_root() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_autoinstall(dir.path(), &LinuxExportOptions::default()).unwrap();
        let k = write_kickstart(dir.path(), &dry()).unwrap();
        assert_eq!((a, k), (dir.path().join("autoinstall.yaml"), dir.path().join("ks.cfg")));
        assert!(std::fs::read_to_string(dir.path().join("ks.cfg")).unwrap().contains("--dry-run"));
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names.len(), 2, "no temp files left: {names:?}");
        assert!(write_autoinstall(&dir.path().join("missing"), &LinuxExportOptions::default()).is_err());
    }

    /// Writes the generated files for manual syntax checks (`sh -n`, a YAML parser):
    /// `PFA_DUMP_DIR=<dir> cargo test dump_samples -- --ignored`
    #[test]
    #[ignore = "writes sample files to PFA_DUMP_DIR"]
    fn dump_samples() {
        let dir = std::path::PathBuf::from(std::env::var("PFA_DUMP_DIR").expect("set PFA_DUMP_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, dry_run) in [("", false), ("-dry", true)] {
            let opts = LinuxExportOptions { dry_run, ..Default::default() };
            std::fs::write(dir.join(format!("autoinstall{name}.yaml")), autoinstall_yaml(&opts).unwrap()).unwrap();
            std::fs::write(dir.join(format!("ks{name}.cfg")), kickstart(&opts).unwrap()).unwrap();
            std::fs::write(dir.join(format!("pre-first-boot{name}.sh")), first_boot_script(dry_run)).unwrap();
        }
    }
}
