//! Safety guard (ADL-0016): no backup source and no restore target may be a critical system path.
//!
//! The check is on the *final* path, after `.`/`..` are folded away and every symlink on the way is
//! followed, so `/tmp/x/../etc/fstab`, `/home/me/link-to-boot/efi/x` and a link to `/proc` are all
//! refused. The logic is pure (the file system is behind [`LinkResolver`]), so it is tested with
//! mocked links on every OS; only [`FsLinks`] touches the disk.
//!
//! What it does *not* cover on purpose: the boot guard (`boot_guard/`) changes the ESP and
//! `/etc/fstab` itself, as a documented, snapshot-backed operation. It never goes through here.

use std::fmt;
use std::path::{Path, PathBuf};

/// Critical locations as lower-case component lists. A path equal to one of these, or below it, is refused.
const FORBIDDEN: &[(&[&str], &str)] = &[
    (&["etc", "fstab"], "/etc/fstab (mount table)"),
    (&["boot"], "/boot (kernel, initramfs, EFI system partition)"),
    (&["etc", "default", "grub"], "/etc/default/grub (bootloader settings)"),
    (&["etc", "crypttab"], "/etc/crypttab (disk encryption)"),
    (&["sys"], "/sys (kernel interface)"),
    (&["proc"], "/proc (kernel interface)"),
    (&["dev"], "/dev (devices)"),
];

/// Symlink hops followed before giving up (a loop is refused, never followed forever).
const MAX_LINK_HOPS: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// The path as it was asked for.
    pub requested: String,
    /// Where it really points, after `..` and symlinks.
    pub resolved: String,
    /// The protected location it lands in.
    pub protected: &'static str,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.requested == self.resolved {
            write!(f, "{} is protected: it is {}", self.requested, self.protected)
        } else {
            write!(f, "{} is protected: it leads to {} ({})", self.requested, self.resolved, self.protected)
        }
    }
}

/// Where a symlink points (`None`: not a link, or it does not exist).
pub trait LinkResolver {
    fn read_link(&self, path: &Path) -> Option<PathBuf>;
}

/// The real file system.
pub struct FsLinks;

impl LinkResolver for FsLinks {
    fn read_link(&self, path: &Path) -> Option<PathBuf> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if meta.file_type().is_symlink() { std::fs::read_link(path).ok() } else { None }
    }
}

/// Splits a path into normal components, treating `\` like `/` and ignoring a leading `\\?\`.
/// Returns `(rooted, parts)`; a drive letter or UNC prefix means "not a Unix path" (`None`).
fn split(path: &str) -> Option<(bool, Vec<String>)> {
    let text = path.replace('\\', "/");
    let rooted = text.starts_with('/');
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return None; // `C:\...` is a Windows path: none of the protected locations exist there
    }
    let parts = text.split('/').filter(|p| !p.is_empty() && *p != ".").map(String::from).collect();
    Some((rooted, parts))
}

/// Folds `..` lexically against an absolute part list (`..` at the root stays at the root).
fn fold(parts: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in parts {
        if p == ".." {
            out.pop();
        } else {
            out.push(p);
        }
    }
    out
}

fn forbidden(parts: &[String]) -> Option<&'static str> {
    FORBIDDEN.iter().find_map(|(prefix, why)| {
        let hit = parts.len() >= prefix.len() && parts.iter().zip(prefix.iter()).all(|(a, b)| a.eq_ignore_ascii_case(b));
        hit.then_some(*why)
    })
}

/// `path` as an absolute, link-free list of components, or an error for a symlink loop.
fn resolve(parts: Vec<String>, links: &dyn LinkResolver) -> Result<Vec<String>, ()> {
    let mut pending: Vec<String> = parts.into_iter().rev().collect(); // next component is `last()`
    let mut done: Vec<String> = Vec::new();
    let mut hops = 0;
    while let Some(next) = pending.pop() {
        if next == ".." {
            done.pop();
            continue;
        }
        done.push(next);
        let here = PathBuf::from(format!("/{}", done.join("/")));
        if let Some(target) = links.read_link(&here) {
            hops += 1;
            if hops > MAX_LINK_HOPS {
                return Err(());
            }
            let link_text = target.to_string_lossy().replace('\\', "/");
            let Some((rooted, tparts)) = split(&link_text) else { continue };
            done.pop();
            if rooted {
                done.clear();
            }
            // The link's own components are walked next, before the rest of the original path.
            pending.extend(tparts.into_iter().rev());
        }
    }
    Ok(done)
}

/// Refuses `path` when it is, or after `..` and symlinks ends up, inside a protected location.
/// `cwd` anchors relative paths. Paths with a drive letter (Windows) are never protected here.
pub fn check_with(path: &Path, cwd: &Path, links: &dyn LinkResolver) -> Result<(), Violation> {
    let requested = path.to_string_lossy().into_owned();
    let Some((rooted, parts)) = split(&requested) else { return Ok(()) };
    let absolute: Vec<String> = if rooted {
        parts
    } else {
        // `..` must be folded against the real working directory, so keep it as a list.
        let Some((_, base)) = split(&cwd.to_string_lossy()) else { return Ok(()) };
        base.into_iter().chain(parts).collect()
    };
    let violation = |resolved: &[String], protected| Violation { requested: requested.clone(), resolved: format!("/{}", resolved.join("/")), protected };

    // 1. Lexical: `/tmp/../etc/fstab` is refused even when no link is involved.
    let lexical = fold(absolute.clone());
    if let Some(why) = forbidden(&lexical) {
        return Err(violation(&lexical, why));
    }
    // 2. With links: every component that is a symlink is replaced by its target.
    match resolve(absolute, links) {
        Ok(real) => match forbidden(&real) {
            Some(why) => Err(violation(&real, why)),
            None => Ok(()),
        },
        Err(()) => Err(violation(&lexical, "a symbolic link loop")),
    }
}

/// [`check_with`] on the real file system and the current directory.
pub fn check(path: &Path) -> Result<(), Violation> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    check_with(path, &cwd, &FsLinks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Links(HashMap<String, String>);

    impl Links {
        fn with(mut self, from: &str, to: &str) -> Self {
            self.0.insert(from.into(), to.into());
            self
        }
    }

    impl LinkResolver for Links {
        fn read_link(&self, path: &Path) -> Option<PathBuf> {
            self.0.get(&path.to_string_lossy().replace('\\', "/")).map(PathBuf::from)
        }
    }

    fn deny(path: &str, links: &Links) -> Violation {
        check_with(Path::new(path), Path::new("/home/bob"), links).expect_err(path)
    }
    fn allow(path: &str, links: &Links) {
        check_with(Path::new(path), Path::new("/home/bob"), links).unwrap_or_else(|v| panic!("{v}"));
    }

    #[test]
    fn every_protected_location_and_everything_below_it_is_refused() {
        let none = Links::default();
        for p in [
            "/etc/fstab", "/etc/default/grub", "/etc/crypttab", "/boot", "/boot/efi", "/boot/efi/EFI/ubuntu/grubx64.efi",
            "/boot/grub/grub.cfg", "/sys", "/sys/class/net", "/proc", "/proc/self/mem", "/dev", "/dev/sda1",
        ] {
            deny(p, &none);
        }
        assert!(deny("/etc/fstab", &none).to_string().contains("/etc/fstab (mount table)"));
    }

    #[test]
    fn ordinary_paths_and_look_alikes_are_allowed() {
        let none = Links::default();
        for p in [
            "/home/bob/.config", "/etc/hosts", "/etc/default/locale", "/etc/fstab.d/x", "/etc/fstabs", "/bootstrap",
            "/developer", "/processing", "/system", "/home/bob/boot", "/home/bob/dev/proc", "/tmp/backup",
        ] {
            allow(p, &none);
        }
        // Windows paths are not Unix critical paths.
        allow(r"C:\boot\x", &none);
        allow(r"D:\etc\fstab", &none);
    }

    #[test]
    fn case_and_separators_do_not_hide_a_protected_path() {
        let none = Links::default();
        for p in ["/ETC/FSTAB", "/Boot/EFI", "//etc//fstab", "/etc/./fstab", "/etc/fstab/", r"\etc\fstab", r"\boot\efi"] {
            deny(p, &none);
        }
    }

    #[test]
    fn dot_dot_cannot_climb_into_a_protected_path() {
        let none = Links::default();
        for p in ["/home/bob/../../etc/fstab", "/tmp/x/../../boot/efi", "/a/b/c/../../../proc/1", "/../../etc/crypttab", "/home/../dev/null"] {
            deny(p, &none);
        }
        // `..` that stays outside is fine, and cannot climb above the root.
        allow("/home/bob/../alice/notes", &none);
        allow("/../../home/bob", &none);
    }

    #[test]
    fn relative_paths_are_judged_from_the_working_directory() {
        let none = Links::default();
        assert!(check_with(Path::new("../../etc/fstab"), Path::new("/home/bob"), &none).is_err());
        assert!(check_with(Path::new("efi/x"), Path::new("/boot"), &none).is_err());
        assert!(check_with(Path::new("notes.txt"), Path::new("/home/bob"), &none).is_ok());
    }

    #[test]
    fn a_symlink_into_a_protected_path_is_followed_and_refused() {
        let links = Links::default()
            .with("/home/bob/esp", "/boot/efi")
            .with("/home/bob/relative", "../../etc/fstab")
            .with("/tmp/chain1", "/tmp/chain2")
            .with("/tmp/chain2", "/proc")
            .with("/var/dev-link", "/dev");
        for p in ["/home/bob/esp", "/home/bob/esp/EFI/ubuntu/x.efi", "/home/bob/relative", "/tmp/chain1/self/environ", "/var/dev-link/sda"] {
            let v = deny(p, &links);
            assert_ne!(v.resolved, p, "{p} was resolved through its link");
        }
        let v = deny("/home/bob/esp/EFI", &links);
        assert_eq!((v.resolved.as_str(), v.protected.starts_with("/boot")), ("/boot/efi/EFI", true));
        assert!(v.to_string().contains("leads to /boot/efi/EFI"));
    }

    #[test]
    fn a_link_in_the_middle_and_dot_dot_after_a_link_are_both_handled() {
        // `/home/bob/lnk` -> `/var/lib`; `/home/bob/lnk/../../etc/fstab` therefore means `/var/etc/fstab`
        // after the link is followed, so `..` climbs from the link *target*, not from the link's folder.
        let links = Links::default().with("/home/bob/lnk", "/var/lib/deep");
        allow("/home/bob/lnk/../../etc/hosts", &links);
        deny("/home/bob/lnk/../../../etc/fstab", &links);
        // A link to a harmless place stays harmless.
        allow("/home/bob/lnk/file", &links);
    }

    #[test]
    fn a_symlink_loop_is_refused_instead_of_followed_forever() {
        let links = Links::default().with("/tmp/a", "/tmp/b").with("/tmp/b", "/tmp/a");
        let v = deny("/tmp/a/x", &links);
        assert_eq!(v.protected, "a symbolic link loop");
    }

    #[test]
    fn the_real_file_system_resolver_reports_plain_files_and_missing_paths_as_not_links() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("plain.txt");
        std::fs::write(&f, b"x").unwrap();
        assert_eq!(FsLinks.read_link(&f), None);
        assert_eq!(FsLinks.read_link(&tmp.path().join("missing")), None);
        assert!(check(&f).is_ok());
    }

    /// A real symlink on a real disk (Unix only; Windows needs a privilege tests do not have).
    #[cfg(unix)]
    #[test]
    fn a_real_symlink_to_boot_efi_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let link = tmp.path().join("esp");
        std::os::unix::fs::symlink("/boot/efi", &link).unwrap();
        let v = check(&link.join("EFI/x.efi")).unwrap_err();
        assert!(v.resolved.starts_with("/boot/efi"), "{v}");
        let fstab = tmp.path().join("tab");
        std::os::unix::fs::symlink("/etc/fstab", &fstab).unwrap();
        assert!(check(&fstab).is_err());
    }
}
