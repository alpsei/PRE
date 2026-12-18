//! Linux backup destinations (ADL-0016): mounted file systems from `/proc/mounts`, free space from
//! `df -Pk`. Parsing is pure and tested with text; only [`list_drives`] reads the real system.

// Only the Linux build calls the real system bindings; the parsers are built and tested everywhere.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::models::{DriveInfo, DriveKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub device: String,
    pub mount_point: String,
    pub fstype: String,
}

/// `/proc/mounts` escapes spaces and tabs in paths as `\040` and `\011`.
fn unescape(s: &str) -> String {
    let (mut out, mut it) = (String::new(), s.chars().peekable());
    while let Some(c) = it.next() {
        if c == '\\' {
            let digits: String = it.clone().take(3).collect();
            if digits.len() == 3 && digits.chars().all(|d| ('0'..='7').contains(&d)) {
                if let Some(ch) = u8::from_str_radix(&digits, 8).ok().map(char::from) {
                    out.push(ch);
                    it.nth(2);
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

pub fn parse_proc_mounts(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some(Mount { device: unescape(f.next()?), mount_point: unescape(f.next()?), fstype: f.next()?.to_string() })
        })
        .collect()
}

/// Kernel and container file systems that can never hold a backup.
const PSEUDO: &[&str] = &[
    "proc", "sysfs", "devtmpfs", "devpts", "tmpfs", "cgroup", "cgroup2", "pstore", "bpf", "securityfs", "debugfs", "tracefs",
    "configfs", "fusectl", "mqueue", "hugetlbfs", "autofs", "binfmt_misc", "overlay", "squashfs", "ramfs", "efivarfs", "nsfs",
    "fuse.gvfsd-fuse", "fuse.portal", "rpc_pipefs", "selinuxfs", "securityfs",
];

/// Mount points of the running system itself (never a destination, even if the file system is real).
const SYSTEM_POINTS: &[&str] = &["/boot", "/snap", "/sys", "/proc", "/dev", "/run/user", "/var/lib/snapd", "/var/lib/docker"];

fn is_candidate(m: &Mount) -> bool {
    !PSEUDO.contains(&m.fstype.as_str())
        && m.mount_point.starts_with('/')
        && !SYSTEM_POINTS.iter().any(|p| m.mount_point == *p || m.mount_point.starts_with(&format!("{p}/")))
        && m.device.starts_with('/')
}

/// What `fstype` is called in the wizard (`vfat` is FAT32 as far as splitting is concerned).
fn display_fs(fstype: &str) -> String {
    match fstype {
        "vfat" | "msdos" => "FAT32".into(),
        "exfat" => "exFAT".into(),
        "ntfs" | "ntfs3" => "NTFS".into(),
        other => other.to_string(),
    }
}

/// `df -Pk <dir>`: (total bytes, free bytes) of the last row.
pub fn parse_df(out: &str) -> Option<(u64, u64)> {
    let row = out.lines().filter(|l| !l.trim().is_empty()).last()?;
    let f: Vec<&str> = row.split_whitespace().collect();
    if f.len() < 6 {
        return None;
    }
    Some((f[1].parse::<u64>().ok()? * 1024, f[3].parse::<u64>().ok()? * 1024))
}

/// The usable mounts as backup destinations. `space` answers `df` for a mount point.
pub fn drives_from(mounts: &[Mount], space: &dyn Fn(&str) -> Option<(u64, u64)>) -> Vec<DriveInfo> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<DriveInfo> = mounts
        .iter()
        .filter(|m| is_candidate(m) && seen.insert(m.mount_point.clone()))
        .map(|m| {
            let removable = ["/media/", "/run/media/", "/mnt/"].iter().any(|p| m.mount_point.starts_with(p));
            let network = m.fstype.starts_with("nfs") || m.fstype == "cifs" || m.fstype.starts_with("fuse.sshfs");
            let (total, free) = space(&m.mount_point).unwrap_or((0, 0));
            DriveInfo {
                root: m.mount_point.clone(),
                label: m.mount_point.rsplit('/').find(|s| !s.is_empty()).unwrap_or("/").to_string(),
                kind: if network { DriveKind::Network } else if removable { DriveKind::Removable } else { DriveKind::Fixed },
                total_bytes: total,
                free_bytes: free,
                filesystem: Some(display_fs(&m.fstype)),
                // The root file system is wiped by a reinstall.
                is_system: m.mount_point == "/",
                ready: total > 0,
                note: (total == 0).then(|| "Not ready: its size could not be read".to_string()),
            }
        })
        .collect();
    out.sort_by(|a, b| a.root.cmp(&b.root));
    out
}

/// The running system's mounts, read with `df -Pk` (a read-only query).
pub fn list_drives() -> Vec<DriveInfo> {
    let Ok(text) = std::fs::read_to_string("/proc/mounts") else { return Vec::new() };
    drives_from(&parse_proc_mounts(&text), &|mp| {
        let out = std::process::Command::new("df").args(["-Pk", mp]).output().ok().filter(|o| o.status.success())?;
        parse_df(&String::from_utf8_lossy(&out.stdout))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTS: &str = "sysfs /sys sysfs rw 0 0\nproc /proc proc rw 0 0\n/dev/nvme0n1p2 / ext4 rw 0 0\n/dev/nvme0n1p1 /boot/efi vfat rw 0 0\n\
tmpfs /run/user/1000 tmpfs rw 0 0\n/dev/loop3 /snap/core22/1033 squashfs ro 0 0\n/dev/sdb1 /media/bob/My\\040USB vfat rw 0 0\n\
/dev/sdc1 /run/media/bob/DATA exfat rw 0 0\n/dev/sda3 /home ext4 rw 0 0\nserver:/x /mnt/nas nfs4 rw 0 0\n/dev/sdb1 /media/bob/My\\040USB vfat rw 0 0\n";

    #[test]
    fn mounts_are_parsed_and_escaped_spaces_restored() {
        let m = parse_proc_mounts(MOUNTS);
        assert_eq!(m.len(), 11);
        assert!(m.iter().any(|m| m.mount_point == "/media/bob/My USB"));
        assert_eq!(unescape(r"a\040b\011c\134d"), "a b\tc\\d");
    }

    #[test]
    fn df_output_gives_total_and_free_in_bytes() {
        let out = "Filesystem     1024-blocks      Used Available Capacity Mounted on\n/dev/sdb1         31457280   1048576  30408704       4% /media/bob/My USB\n";
        assert_eq!(parse_df(out), Some((31457280 * 1024, 30408704 * 1024)));
        assert_eq!(parse_df("Filesystem\n"), None);
        assert_eq!(parse_df(""), None);
    }

    #[test]
    fn only_real_user_mounts_are_destinations_and_the_root_is_marked_as_system() {
        let space = |mp: &str| (mp != "/mnt/nas").then_some((100 << 30, 40 << 30));
        let d = drives_from(&parse_proc_mounts(MOUNTS), &space);
        let roots: Vec<&str> = d.iter().map(|d| d.root.as_str()).collect();
        // No /sys, /proc, tmpfs, snap loops, /boot/efi; the USB stick appears once.
        assert_eq!(roots, ["/", "/home", "/media/bob/My USB", "/run/media/bob/DATA"]);
        let by = |r: &str| d.iter().find(|d| d.root == r).unwrap();
        assert!(by("/").is_system && !by("/home").is_system);
        assert!(matches!(by("/media/bob/My USB").kind, DriveKind::Removable));
        assert_eq!(by("/media/bob/My USB").filesystem.as_deref(), Some("FAT32"));
        assert_eq!(by("/run/media/bob/DATA").filesystem.as_deref(), Some("exFAT"));
        assert!(by("/media/bob/My USB").ready && by("/media/bob/My USB").free_bytes == 40 << 30);
        // FAT32 is detected, so the backup splits at 2 GiB exactly as on Windows.
        assert!(crate::storage::is_fat_family(by("/media/bob/My USB").filesystem.as_deref()));
    }

    #[test]
    fn a_mount_whose_size_cannot_be_read_is_listed_but_not_ready() {
        let m = vec![Mount { device: "/dev/sdb1".into(), mount_point: "/mnt/x".into(), fstype: "ext4".into() }];
        let d = drives_from(&m, &|_| None);
        assert_eq!((d.len(), d[0].ready), (1, false));
        // NFS shows up as a network drive.
        let n = vec![Mount { device: "/dev/x".into(), mount_point: "/mnt/nas".into(), fstype: "nfs4".into() }];
        assert!(matches!(drives_from(&n, &|_| Some((1, 1)))[0].kind, DriveKind::Network));
    }
}
