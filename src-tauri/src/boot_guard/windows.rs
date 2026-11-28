//! The real [`BootOps`] for Windows: PowerShell for the partition table, `mountvol` for the ESP,
//! `bcdedit` for firmware entries.
//!
//! **This code is never run during development or in unit tests** (host safety rules); it is run
//! only by the user inside a virtual machine. The pure parts (argument building, validation,
//! parsing in `parse.rs`) are tested. Its guarantees:
//! * `mountvol <X>: /S` assigns a temporary letter, and only a letter assigned by this object is removed;
//! * `register_entry` copies `{bootmgr}`, points the copy at a `\EFI\<dir>\*.efi` loader and
//!   appends it to the firmware display order (`/addlast`). It never deletes an entry, never
//!   changes the default entry and never edits `{bootmgr}` itself.

use std::cell::Cell;
use std::path::Path;

use super::parse;
use super::uuid::from_serial;
use super::{BootEntry, BootOps, MountedEsp, PartitionInfo, is_microsoft_dir};
use crate::restore::hidden_command;

/// Read-only: partitions joined with their volume's filesystem and serial number.
const PARTITIONS_SCRIPT: &str = "$v = Get-CimInstance Win32_Volume; \
    Get-Partition | ForEach-Object { $p = $_; $m = $null; \
    foreach ($a in $p.AccessPaths) { $m = $v | Where-Object { $_.DeviceID -eq $a } | Select-Object -First 1; if ($m) { break } }; \
    [pscustomobject]@{ Disk = $p.DiskNumber; Number = $p.PartitionNumber; Size = $p.Size; GptType = [string]$p.GptType; \
    Fs = $m.FileSystem; Serial = $m.SerialNumber; Label = $m.Label } } | ConvertTo-Json -Compress";

#[derive(Default)]
pub struct WindowsBootOps {
    /// The drive letter this object assigned to the ESP, if any.
    assigned: Cell<Option<char>>,
}

impl WindowsBootOps {
    pub fn new() -> Self {
        Self::default()
    }
}

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = hidden_command(program).args(args).output().map_err(|e| format!("cannot run {program}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status.success() {
        Ok(stdout)
    } else {
        let detail = format!("{}{}", stdout.trim(), String::from_utf8_lossy(&out.stderr).trim());
        Err(format!("{program} {} failed ({}): {detail}", args.first().copied().unwrap_or(""), out.status))
    }
}

fn powershell(script: &str) -> Result<String, String> {
    run("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", script])
}

/// First unused letter from `S:` upward.
fn free_letter() -> Option<char> {
    ('S'..='Z').chain('D'..='R').find(|l| !Path::new(&format!("{l}:\\")).exists())
}

impl BootOps for WindowsBootOps {
    fn partitions(&self) -> Result<Vec<PartitionInfo>, String> {
        parse::parse_partitions_json(&powershell(PARTITIONS_SCRIPT)?)
    }

    fn mount_esp(&self) -> Result<MountedEsp, String> {
        if let Some(letter) = self.assigned.get() {
            return Ok(MountedEsp { root: format!("{letter}:\\").into(), uuid: self.read_serial(letter) });
        }
        let letter = free_letter().ok_or("no free drive letter to mount the EFI System Partition")?;
        run("mountvol", &[&format!("{letter}:"), "/S"])
            .map_err(|e| format!("{e} (administrator rights are required, and the machine must boot in UEFI mode)"))?;
        self.assigned.set(Some(letter));
        Ok(MountedEsp { root: format!("{letter}:\\").into(), uuid: self.read_serial(letter) })
    }

    fn unmount_esp(&self, esp: &MountedEsp) -> Result<(), String> {
        // Only ever remove the letter this object assigned, whatever `esp` says.
        let Some(letter) = self.assigned.get() else { return Ok(()) };
        if esp.root != Path::new(&format!("{letter}:\\")) {
            return Err("refusing to unmount a drive this program did not mount".into());
        }
        run("mountvol", &[&format!("{letter}:"), "/D"])?;
        self.assigned.set(None);
        Ok(())
    }

    fn boot_entries(&self) -> Result<Vec<BootEntry>, String> {
        Ok(parse::parse_bcdedit_firmware(&run("bcdedit", &["/enum", "firmware"])?))
    }

    fn register_entry(&self, esp: &MountedEsp, entry: &BootEntry) -> Result<(), String> {
        validate_entry(entry)?;
        let path = entry.path.as_deref().unwrap_or_default();
        let letter = esp.root.to_string_lossy().chars().next().ok_or("ESP is not mounted")?;
        let copy = copy_args(&entry.description);
        let copy_refs: Vec<&str> = copy.iter().map(String::as_str).collect();
        let copied = run("bcdedit", &copy_refs)?;
        let id = parse::parse_new_entry_id(&copied).ok_or("bcdedit did not report the new entry's id")?;
        for args in [
            set_args(&id, "device", &format!("partition={letter}:")),
            set_args(&id, "path", path),
            displayorder_args(&id),
        ] {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            run("bcdedit", &refs)?;
        }
        Ok(())
    }
}

impl WindowsBootOps {
    fn read_serial(&self, letter: char) -> Option<String> {
        let script = format!("(Get-CimInstance Win32_Volume -Filter \"DriveLetter='{letter}:'\").SerialNumber");
        let text = powershell(&script).ok()?;
        text.trim().parse::<u32>().ok().map(from_serial)
    }
}

/// An entry may only point at a `.efi` file in a non-Microsoft `\EFI\<dir>\`.
fn validate_entry(entry: &BootEntry) -> Result<(), String> {
    let path = entry.path.as_deref().ok_or("the entry has no loader path")?;
    let comps: Vec<&str> = path.split('\\').collect();
    let ok = comps.len() >= 4
        && comps[0].is_empty()
        && comps[1].eq_ignore_ascii_case("EFI")
        && !is_microsoft_dir(comps[2])
        && comps[2..].iter().all(|c| !c.is_empty() && *c != ".." && *c != "." && !c.contains([':', '/']))
        && path.to_ascii_lowercase().ends_with(".efi");
    if !ok {
        return Err(format!("refusing to register an entry for {path:?}"));
    }
    let d = &entry.description;
    if d.trim().is_empty() || d.chars().count() > 80 || d.chars().any(char::is_control) {
        return Err("the entry's description is empty, too long or contains control characters".into());
    }
    Ok(())
}

fn copy_args(description: &str) -> Vec<String> {
    ["/copy", "{bootmgr}", "/d", description].map(String::from).to_vec()
}

fn set_args(id: &str, key: &str, value: &str) -> Vec<String> {
    ["/set", id, key, value].map(String::from).to_vec()
}

/// Appends only; the existing order and the default entry are untouched.
fn displayorder_args(id: &str) -> Vec<String> {
    ["/set", "{fwbootmgr}", "displayorder", id, "/addlast"].map(String::from).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str) -> BootEntry {
        BootEntry { id: String::new(), description: "ubuntu".into(), path: Some(path.into()) }
    }

    #[test]
    fn only_non_microsoft_efi_loaders_may_be_registered() {
        assert!(validate_entry(&entry(r"\EFI\ubuntu\shimx64.efi")).is_ok());
        assert!(validate_entry(&entry(r"\efi\fedora\grub\grubx64.EFI")).is_ok());
        for bad in [
            r"\EFI\Microsoft\Boot\bootmgfw.efi",
            r"\EFI\MICROSOFT.\Boot\x.efi",
            r"\EFI\ubuntu\..\Microsoft\x.efi",
            r"\Windows\System32\x.efi",
            r"\EFI\ubuntu\shim.exe",
            r"\EFI\x.efi",
            r"EFI\ubuntu\shim.efi",
            r"\EFI\ub:untu\shim.efi",
        ] {
            assert!(validate_entry(&entry(bad)).is_err(), "{bad}");
        }
        let mut e = entry(r"\EFI\ubuntu\shimx64.efi");
        e.description = "bad\nname".into();
        assert!(validate_entry(&e).is_err());
        e.path = None;
        assert!(validate_entry(&e).is_err());
    }

    #[test]
    fn bcdedit_arguments_only_append_and_never_delete_or_change_the_default() {
        let all: Vec<Vec<String>> = vec![
            copy_args("ubuntu"),
            set_args("{0d1f2c53-0000-1111-2222-333344445555}", "device", "partition=S:"),
            set_args("{0d1f2c53-0000-1111-2222-333344445555}", "path", r"\EFI\ubuntu\shimx64.efi"),
            displayorder_args("{0d1f2c53-0000-1111-2222-333344445555}"),
        ];
        assert_eq!(all[0], ["/copy", "{bootmgr}", "/d", "ubuntu"]);
        assert_eq!(all[3], ["/set", "{fwbootmgr}", "displayorder", "{0d1f2c53-0000-1111-2222-333344445555}", "/addlast"]);
        for args in &all {
            for forbidden in ["/delete", "/deletevalue", "/default", "/bootsequence", "/export", "/import", "/store"] {
                assert!(!args.iter().any(|a| a.eq_ignore_ascii_case(forbidden)), "{args:?}");
            }
            // {bootmgr} is only ever the *source* of a copy, never modified in place.
            if args[0] == "/set" {
                assert_ne!(args[1], "{bootmgr}");
            }
        }
    }
}
