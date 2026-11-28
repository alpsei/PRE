//! Parsers for the text the Windows tools print. Pure functions, tested on sample output.

use serde_json::Value;

use super::uuid::from_serial;
use super::{BootEntry, PartitionInfo, PartitionKind};

const GPT_ESP: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
const GPT_MSR: &str = "e3c9e316-0b5c-4db8-817d-f92df00215ae";
const GPT_RECOVERY: &str = "de94bba4-06d1-4d40-a16a-bfd50179d6ac";
const GPT_BASIC: &str = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7";

pub fn kind_from_gpt_type(gpt: &str) -> PartitionKind {
    match gpt.trim().trim_matches(['{', '}']).to_ascii_lowercase().as_str() {
        GPT_ESP => PartitionKind::Esp,
        GPT_MSR => PartitionKind::Msr,
        GPT_RECOVERY => PartitionKind::Recovery,
        GPT_BASIC => PartitionKind::Basic,
        _ => PartitionKind::Other,
    }
}

/// Output of the partition query in `windows.rs`: one JSON object, or an array of them, with
/// `Disk`, `Number`, `Size`, `GptType`, `Fs`, `Serial` (decimal 32-bit) and `Label`.
pub fn parse_partitions_json(text: &str) -> Result<Vec<PartitionInfo>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_str(text).map_err(|e| format!("unreadable partition list: {e}"))?;
    let items = match value {
        Value::Array(items) => items,
        single @ Value::Object(_) => vec![single],
        _ => return Err("unexpected partition list format".into()),
    };
    Ok(items
        .iter()
        .map(|p| {
            let text = |k: &str| p.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
            let kind = text("GptType").map_or(PartitionKind::Other, |g| kind_from_gpt_type(&g));
            let filesystem = text("Fs");
            let fat = filesystem.as_deref().is_some_and(|f| f.to_ascii_uppercase().starts_with("FAT"));
            let fs_uuid = p
                .get("Serial")
                .and_then(Value::as_u64)
                .and_then(|s| u32::try_from(s).ok())
                .filter(|_| fat)
                .map(from_serial);
            PartitionInfo {
                disk: p.get("Disk").and_then(Value::as_u64).unwrap_or(0) as u32,
                number: p.get("Number").and_then(Value::as_u64).unwrap_or(0) as u32,
                kind,
                size_bytes: p.get("Size").and_then(Value::as_u64).unwrap_or(0),
                filesystem,
                fs_uuid,
                label: text("Label"),
            }
        })
        .collect())
}

/// Entries of `bcdedit /enum firmware`. Key names are localized on non-English Windows, so
/// blocks are read by position (identifier, device, path, description) and the loader path is
/// recognized by its `.efi` value. Blocks without a loader (the firmware manager itself, PXE...) are skipped.
pub fn parse_bcdedit_firmware(text: &str) -> Vec<BootEntry> {
    let mut entries = Vec::new();
    for block in text.replace("\r\n", "\n").split("\n\n") {
        let mut lines = block.lines().map(str::trim_end).filter(|l| !l.trim().is_empty());
        // Header, then a dashed separator; anything else is not an entry block.
        if !lines.by_ref().any(|l| !l.is_empty() && l.chars().all(|c| c == '-')) {
            continue;
        }
        let data: Vec<(String, String)> = lines.filter_map(split_key_value).collect();
        let Some(id) = data.first().map(|(_, v)| v.clone()).filter(|v| v.starts_with('{')) else {
            continue;
        };
        let Some(path) = data.iter().map(|(_, v)| v).find(|v| v.to_ascii_lowercase().ends_with(".efi")).cloned() else {
            continue;
        };
        let description = data
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("description"))
            .or_else(|| data.get(3))
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        entries.push(BootEntry { id, description, path: Some(path) });
    }
    entries
}

/// `key   value`, separated by two or more spaces.
fn split_key_value(line: &str) -> Option<(String, String)> {
    let i = line.find("  ")?;
    let (key, value) = (line[..i].trim(), line[i..].trim());
    (!key.is_empty() && !value.is_empty()).then(|| (key.to_string(), value.to_string()))
}

/// The `{guid}` that `bcdedit /copy` reports, whatever the language of the message.
pub fn parse_new_entry_id(text: &str) -> Option<String> {
    let start = text.rfind('{')?;
    let end = start + text[start..].find('}')?;
    let id = &text[start..=end];
    let inner = &id[1..id.len() - 1];
    (inner.len() == 36 && inner.chars().all(|c| c.is_ascii_hexdigit() || c == '-')).then(|| id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partitions_json_single_object_and_array() {
        let one = r#"{"Disk":0,"Number":1,"Size":272629760,"GptType":"{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}","Fs":"FAT32","Serial":3000000000,"Label":"SYSTEM"}"#;
        let p = parse_partitions_json(one).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].kind, p[0].filesystem.as_deref(), p[0].label.as_deref()), (PartitionKind::Esp, Some("FAT32"), Some("SYSTEM")));
        assert_eq!(p[0].fs_uuid.as_deref(), Some("B2D0-5E00"));
        assert_eq!(p[0].size_bytes, 272_629_760);

        let many = format!(
            r#"[{one},{{"Disk":0,"Number":2,"Size":16777216,"GptType":"{{E3C9E316-0B5C-4DB8-817D-F92DF00215AE}}","Fs":null,"Serial":null,"Label":null}},
                {{"Disk":0,"Number":3,"Size":500000000000,"GptType":"{{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}}","Fs":"NTFS","Serial":123,"Label":"OS"}},
                {{"Disk":1,"Number":1,"Size":1,"GptType":"{{0fc63daf-8483-4772-8e79-3d69d8477de4}}","Fs":null,"Serial":null,"Label":null}}]"#
        );
        let p = parse_partitions_json(&many).unwrap();
        assert_eq!(p.iter().map(|x| x.kind).collect::<Vec<_>>(), [PartitionKind::Esp, PartitionKind::Msr, PartitionKind::Basic, PartitionKind::Other]);
        // Only FAT volumes get a UUID: an NTFS serial is not an fstab UUID.
        assert_eq!(p[2].fs_uuid, None);
        assert_eq!(parse_partitions_json("  ").unwrap(), vec![]);
        assert!(parse_partitions_json("not json").is_err());
    }

    const ENGLISH: &str = "Firmware Boot Manager\n---------------------\nidentifier              {fwbootmgr}\ndisplayorder            {bootmgr}\n                        {0d1f2c53-0000-1111-2222-333344445555}\ntimeout                 1\n\nFirmware Application (101fffff)\n-------------------------------\nidentifier              {bootmgr}\ndevice                  partition=\\Device\\HarddiskVolume1\npath                    \\EFI\\Microsoft\\Boot\\bootmgfw.efi\ndescription             Windows Boot Manager\n\nFirmware Application (101fffff)\n-------------------------------\nidentifier              {0d1f2c53-0000-1111-2222-333344445555}\ndevice                  partition=\\Device\\HarddiskVolume1\npath                    \\EFI\\ubuntu\\shimx64.efi\ndescription             ubuntu\n\nFirmware Application (101fffff)\n-------------------------------\nidentifier              {aaaaaaaa-0000-1111-2222-333344445555}\ndescription             EFI Network\n";

    #[test]
    fn firmware_entries_are_read_and_non_loaders_skipped() {
        let e = parse_bcdedit_firmware(ENGLISH);
        assert_eq!(e.len(), 2, "{e:?}");
        assert_eq!(e[0].id, "{bootmgr}");
        assert!(e[0].is_windows());
        assert_eq!(e[1].description, "ubuntu");
        assert_eq!(e[1].path.as_deref(), Some(r"\EFI\ubuntu\shimx64.efi"));
        assert!(!e[1].is_windows());
    }

    #[test]
    fn localized_key_names_still_parse_by_position() {
        let german = "Firmwareanwendung (101fffff)\n----------------------------\nBezeichner              {0d1f2c53-0000-1111-2222-333344445555}\nGerät                   partition=\\Device\\HarddiskVolume1\nPfad                    \\EFI\\fedora\\shimx64.efi\nBeschreibung            Fedora\n";
        let e = parse_bcdedit_firmware(&german.replace('\n', "\r\n"));
        assert_eq!(e.len(), 1);
        assert_eq!((e[0].description.as_str(), e[0].path.as_deref()), ("Fedora", Some(r"\EFI\fedora\shimx64.efi")));
    }

    #[test]
    fn copy_output_yields_the_new_guid_in_any_language() {
        let en = "The entry was successfully copied to {0d1f2c53-0000-1111-2222-333344445555}.";
        let tr = "Girdi {0d1f2c53-0000-1111-2222-333344445555} öğesine başarıyla kopyalandı.";
        for t in [en, tr] {
            assert_eq!(parse_new_entry_id(t).as_deref(), Some("{0d1f2c53-0000-1111-2222-333344445555}"));
        }
        assert_eq!(parse_new_entry_id("{bootmgr}"), None);
        assert_eq!(parse_new_entry_id("no guid here"), None);
    }
}
