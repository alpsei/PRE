//! Reads generated answer files back and reports any directive that would let an installer touch
//! partitions on its own. The wizard shows this as a live check (not a fixed badge), and the tests
//! run it over every generator output.
//!
//! * `autounattend.xml`: no `DiskConfiguration`, `WillWipeDisk`, `CreatePartitions`,
//!   `ModifyPartitions` or `InstallTo` element, so Windows Setup shows its disk screen.
//! * `autoinstall.yaml`: no `storage:` / `identity:` section, and both are listed under
//!   `interactive-sections`, so subiquity asks.
//! * `ks.cfg`: none of the Kickstart storage commands, so Anaconda opens Installation Destination.

const WINDOWS_FORBIDDEN: &[&str] = &["DiskConfiguration", "WillWipeDisk", "CreatePartitions", "ModifyPartitions", "InstallTo"];
const KICKSTART_FORBIDDEN: &[&str] = &["autopart", "clearpart", "zerombr", "part", "volgroup", "logvol", "bootloader", "ignoredisk", "reqpart", "raid", "btrfs"];

/// Lines that are neither blank nor comments.
fn active(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with(['#']))
}

/// Disk directives found in an `autounattend.xml` (empty = safe). XML comments are ignored.
pub fn windows_problems(xml: &str) -> Vec<String> {
    let mut without_comments = String::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<!--") {
        without_comments.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => {
                rest = "";
                break;
            }
        }
    }
    without_comments.push_str(rest);
    WINDOWS_FORBIDDEN.iter().filter(|t| without_comments.contains(*t)).map(|t| t.to_string()).collect()
}

/// Storage sections in an `autoinstall.yaml`, plus a missing interactive-sections entry.
pub fn ubuntu_problems(yaml: &str) -> Vec<String> {
    let mut problems: Vec<String> = Vec::new();
    for line in active(yaml) {
        let key = line.trim_start();
        for section in ["storage:", "identity:"] {
            if key.starts_with(section) && !problems.iter().any(|p| p == section) {
                problems.push(section.trim_end_matches(':').to_string() + " section");
            }
        }
    }
    let interactive = |name: &str| active(yaml).any(|l| l.trim() == format!("- {name}"));
    if !yaml.contains("interactive-sections") || !interactive("storage") {
        problems.push("storage is not listed under interactive-sections".into());
    }
    problems
}

/// Kickstart storage commands in a `ks.cfg`.
pub fn fedora_problems(ks: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for line in active(ks) {
        let word = line.split_whitespace().next().unwrap_or("");
        if KICKSTART_FORBIDDEN.contains(&word) && !found.iter().any(|f| f == word) {
            found.push(word.to_string());
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unattend::autounattend::{self, UnattendOptions};
    use crate::unattend::linux_export::{self, LinuxExportOptions};

    #[test]
    fn everything_the_generators_write_passes() {
        assert!(windows_problems(&autounattend::generate(&UnattendOptions::default()).unwrap()).is_empty());
        assert!(ubuntu_problems(&linux_export::autoinstall_yaml(&LinuxExportOptions::default()).unwrap()).is_empty());
        assert!(fedora_problems(&linux_export::kickstart(&LinuxExportOptions::default()).unwrap()).is_empty());
    }

    #[test]
    fn disk_directives_are_found_and_comments_are_not_mistaken_for_them() {
        let xml = "<unattend><!-- no DiskConfiguration here --><settings><DiskConfiguration><WillWipeDisk>true</WillWipeDisk></DiskConfiguration></settings></unattend>";
        assert_eq!(windows_problems(xml), ["DiskConfiguration", "WillWipeDisk"]);
        assert!(windows_problems("<a><!-- DiskConfiguration CreatePartitions --></a>").is_empty());
        assert!(windows_problems("<a><!-- never closed DiskConfiguration").is_empty());

        let yaml = "#cloud-config\nautoinstall:\n  version: 1\n  storage:\n    layout:\n      name: lvm\n";
        let problems = ubuntu_problems(yaml);
        assert!(problems.contains(&"storage section".to_string()) && problems.iter().any(|p| p.contains("interactive-sections")), "{problems:?}");
        assert!(ubuntu_problems("autoinstall:\n  interactive-sections:\n    - identity\n").iter().any(|p| p.contains("interactive-sections")));
        assert!(ubuntu_problems("# storage:\nautoinstall:\n  interactive-sections:\n    - storage\n").is_empty());

        let ks = "# autopart\nlang en_US\nautopart --type=lvm\nclearpart --all\npart /boot --size=500\nzerombr\n";
        assert_eq!(fedora_problems(ks), ["autopart", "clearpart", "part", "zerombr"]);
        assert!(fedora_problems("lang en_US\npartition_note\n").is_empty(), "whole words only");
    }
}
