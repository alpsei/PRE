//! Filesystem UUID formats. FAT/ESP volumes use a 32-bit serial shown as `XXXX-XXXX`.

/// Normalizes a FAT volume serial to uppercase `XXXX-XXXX`.
/// Accepts `1a2b-3c4d`, `1A2B3C4D`, `0x1a2b3c4d` and the same with surrounding whitespace or quotes.
pub fn normalize_fat_uuid(raw: &str) -> Option<String> {
    let s = raw.trim().trim_matches(['"', '\'']).trim();
    let s = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    if !s.is_ascii() {
        return None; // also keeps the byte slicing below on character boundaries
    }
    let digits: String = match s.len() {
        8 if s.chars().all(|c| c.is_ascii_hexdigit()) => s.to_string(),
        9 if s.as_bytes()[4] == b'-' => {
            let joined = format!("{}{}", &s[..4], &s[5..]);
            if !joined.chars().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            joined
        }
        _ => return None,
    };
    let up = digits.to_ascii_uppercase();
    Some(format!("{}-{}", &up[..4], &up[4..]))
}

/// The Windows `Win32_Volume.SerialNumber` (a decimal `u32`) as `XXXX-XXXX`.
pub fn from_serial(serial: u32) -> String {
    format!("{:04X}-{:04X}", serial >> 16, serial & 0xFFFF)
}

/// Case-insensitive equality of two FAT UUIDs in any accepted spelling.
pub fn same_fat_uuid(a: &str, b: &str) -> bool {
    matches!((normalize_fat_uuid(a), normalize_fat_uuid(b)), (Some(x), Some(y)) if x == y)
}

/// Normalizes a standard 36-character GUID (ext4, btrfs, xfs, ...) to lowercase.
pub fn normalize_guid(raw: &str) -> Option<String> {
    let s = raw.trim().trim_matches(['"', '\'']);
    let ok = s.len() == 36
        && s.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() });
    ok.then(|| s.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_normalize_to_upper_hyphenated() {
        for raw in ["1a2b-3c4d", "1A2B-3C4D", "1a2b3c4d", " 0x1A2B3C4D ", "\"1a2b-3c4d\"", "'1A2B3C4D'"] {
            assert_eq!(normalize_fat_uuid(raw).as_deref(), Some("1A2B-3C4D"), "{raw:?}");
        }
    }

    #[test]
    fn malformed_values_are_rejected() {
        for raw in ["", "1A2B", "1A2B-3C4", "1A2B_3C4D", "GHIJ-KLMN", "1A2B-3C4D-5E6F", "1A2B3C4D5", "1A2-B3C4D", "x'; rm -rf /"] {
            assert_eq!(normalize_fat_uuid(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn windows_serial_numbers_match_what_linux_prints() {
        assert_eq!(from_serial(0x1A2B_3C4D), "1A2B-3C4D");
        assert_eq!(from_serial(0x0000_00FF), "0000-00FF");
        assert_eq!(from_serial(0xFFFF_FFFF), "FFFF-FFFF");
        assert_eq!(from_serial(3_000_000_000), "B2D0-5E00");
    }

    #[test]
    fn comparison_ignores_case_and_spelling() {
        assert!(same_fat_uuid("abcd-1234", "ABCD1234"));
        assert!(!same_fat_uuid("abcd-1234", "abcd-1235"));
        assert!(!same_fat_uuid("nope", "nope"));
    }

    #[test]
    fn guids_are_lowercased_and_validated() {
        assert_eq!(normalize_guid("3F2504E0-4F89-11D3-9A0C-0305E82C3301").as_deref(), Some("3f2504e0-4f89-11d3-9a0c-0305e82c3301"));
        assert_eq!(normalize_guid("3f2504e04f8911d39a0c0305e82c3301"), None);
        assert_eq!(normalize_guid("zz2504e0-4f89-11d3-9a0c-0305e82c3301"), None);
    }
}
