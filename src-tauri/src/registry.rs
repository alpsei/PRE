//! Registry entries carried in a bundle, restored only on Windows from a Windows backup.
//!
//! Hard rules (enforced by [`normalize_key`], covered by tests):
//! * only the current user's hive below `HKCU\Software\` is ever written, never `HKLM`, never
//!   `HKCU\Environment`, never another hive;
//! * keys that start programs or change security policy (`Run`, `RunOnce`, `Policies`, `Winlogon`,
//!   `Image File Execution Options`, `Windows NT\CurrentVersion\Windows`) are refused even if a
//!   manifest lists them: a checksum proves a bundle is intact, not that it is benign;
//! * every write goes through [`RegistryOps`]. The real one runs `reg.exe add` (argument list, no
//!   shell) and is never run in development or tests; tests use a recording mock.

use serde::{Deserialize, Serialize};

use crate::restore::hidden_command;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryEntry {
    /// `HKCU\Software\Vendor\App` (`HKEY_CURRENT_USER\...` is accepted too).
    pub key: String,
    #[serde(default)]
    pub values: Vec<RegistryValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryValue {
    /// Empty = the key's default value.
    pub name: String,
    #[serde(flatten)]
    pub data: RegistryData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RegistryData {
    String(String),
    ExpandString(String),
    Dword(u32),
    Qword(u64),
    MultiString(Vec<String>),
    /// Lowercase or uppercase hex, two digits per byte.
    Binary(String),
}

pub trait RegistryOps {
    /// Writes one value below `HKCU`; `subkey` is already validated (`Software\...`).
    fn set_value(&self, subkey: &str, value: &RegistryValue) -> Result<(), String>;
}

const MAX_BINARY_BYTES: usize = 1 << 20;
const MAX_NAME_CHARS: usize = 255;

/// Sub-keys (below `Software\`) that start programs or alter policy.
const FORBIDDEN: &[&str] = &[
    r"microsoft\windows\currentversion\run",
    r"microsoft\windows\currentversion\runonce",
    r"microsoft\windows\currentversion\runservices",
    r"microsoft\windows\currentversion\policies",
    r"microsoft\windows\currentversion\explorer\shell folders",
    r"microsoft\windows nt\currentversion\winlogon",
    r"microsoft\windows nt\currentversion\windows",
    r"microsoft\windows nt\currentversion\image file execution options",
    r"microsoft\command processor",
    r"policies",
    r"classes",
];

/// `HKCU\Software\X\Y` -> `Software\X\Y`, or the reason the key is refused.
pub fn normalize_key(key: &str) -> Result<String, String> {
    let key = key.trim();
    let (hive, rest) = key.split_once('\\').ok_or_else(|| format!("{key:?} is not a registry key path"))?;
    if !hive.eq_ignore_ascii_case("HKCU") && !hive.eq_ignore_ascii_case("HKEY_CURRENT_USER") {
        return Err(format!("{key}: only HKCU\\Software is restored (never HKLM or another hive)"));
    }
    let parts: Vec<&str> = rest.split('\\').collect();
    if parts.iter().any(|p| p.is_empty() || *p == "." || *p == ".." || p.contains(['\0', '/'])) {
        return Err(format!("{key}: unsafe key path"));
    }
    if !parts[0].eq_ignore_ascii_case("Software") || parts.len() < 2 {
        return Err(format!("{key}: only keys below HKCU\\Software are restored"));
    }
    let below = parts[1..].join("\\").to_lowercase();
    if let Some(bad) = FORBIDDEN.iter().find(|f| below == **f || below.starts_with(&format!("{f}\\"))) {
        return Err(format!("{key}: refused, {bad:?} can start programs or change policy"));
    }
    Ok(parts.join("\\"))
}

fn decode_hex(hex: &str) -> Result<Vec<u8>, String> {
    let hex = hex.trim();
    if hex.len() % 2 != 0 || !hex.is_ascii() {
        return Err("binary value is not valid hex".into());
    }
    if hex.len() / 2 > MAX_BINARY_BYTES {
        return Err("binary value is too large".into());
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| "binary value is not valid hex".to_string()))
        .collect()
}

/// Checks one value: name length and characters, hex and string contents.
pub fn validate_value(v: &RegistryValue) -> Result<(), String> {
    if v.name.chars().count() > MAX_NAME_CHARS || v.name.contains('\0') {
        return Err(format!("invalid value name {:?}", v.name));
    }
    match &v.data {
        RegistryData::String(s) | RegistryData::ExpandString(s) if s.contains('\0') => Err("string contains NUL".into()),
        RegistryData::MultiString(items) if items.iter().any(|s| s.is_empty() || s.contains('\0')) => {
            Err("multi-string items must be non-empty and free of NUL".into())
        }
        RegistryData::Binary(hex) => decode_hex(hex).map(|_| ()),
        _ => Ok(()),
    }
}

/// `reg add` arguments for one value (no shell is involved, so no quoting is needed).
pub fn reg_add_args(subkey: &str, v: &RegistryValue) -> Result<Vec<String>, String> {
    validate_value(v)?;
    let mut args = vec!["add".to_string(), format!(r"HKCU\{subkey}")];
    if v.name.is_empty() {
        args.push("/ve".into());
    } else {
        args.extend(["/v".into(), v.name.clone()]);
    }
    let (kind, data) = match &v.data {
        RegistryData::String(s) => ("REG_SZ", s.clone()),
        RegistryData::ExpandString(s) => ("REG_EXPAND_SZ", s.clone()),
        RegistryData::Dword(n) => ("REG_DWORD", n.to_string()),
        RegistryData::Qword(n) => ("REG_QWORD", n.to_string()),
        RegistryData::MultiString(items) => ("REG_MULTI_SZ", items.join("\\0")),
        RegistryData::Binary(hex) => ("REG_BINARY", hex.trim().to_lowercase()),
    };
    args.extend(["/t".into(), kind.into(), "/d".into(), data, "/f".into()]);
    if matches!(v.data, RegistryData::MultiString(_)) {
        args.extend(["/s".into(), "\\0".into()]);
    }
    Ok(args)
}

/// The real implementation: `reg.exe add`. Never run in development or tests.
pub struct WinRegistry;

impl RegistryOps for WinRegistry {
    fn set_value(&self, subkey: &str, value: &RegistryValue) -> Result<(), String> {
        let args = reg_add_args(subkey, value)?;
        let out = hidden_command("reg").args(&args).output().map_err(|e| format!("cannot run reg.exe: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!("reg add failed: {}", String::from_utf8_lossy(&out.stderr).trim()))
        }
    }
}

// ---- Capture at backup time ------------------------------------------------------------------

/// Reads an app's registry key as the text of a `.reg` export. The real one runs `reg export`;
/// tests use canned text.
pub trait RegistryReader {
    /// The `.reg` text for `key` (`HKCU\Software\...`) and everything below it, or `None` if the key does not exist.
    fn export_key(&self, key: &str) -> Result<Option<String>, String>;
}

/// Most values captured for one app; a bigger key is almost certainly not a settings key.
const MAX_VALUES_PER_APP: usize = 5000;

/// `reg export` (read-only on the registry; the temp file is removed right away). Never run in tests.
pub struct RegExeReader;

impl RegistryReader for RegExeReader {
    fn export_key(&self, key: &str) -> Result<Option<String>, String> {
        normalize_key(key)?; // never export anything this module would refuse to restore
        let tmp = std::env::temp_dir().join(format!("pre-reg-{}-{}.reg", std::process::id(), key.len()));
        let out = hidden_command("reg")
            .args(["export", key])
            .arg(&tmp)
            .arg("/y")
            .output()
            .map_err(|e| format!("cannot run reg.exe: {e}"))?;
        if !out.status.success() {
            return Ok(None); // the key is not there: the app simply has no registry settings
        }
        let bytes = std::fs::read(&tmp).map_err(|e| format!("cannot read the export: {e}"));
        let _ = std::fs::remove_file(&tmp);
        Ok(Some(decode_reg_file(&bytes?)))
    }
}

/// `.reg` files are UTF-16LE with a byte-order mark; older tools write ANSI.
pub fn decode_reg_file(bytes: &[u8]) -> String {
    match bytes {
        [0xFF, 0xFE, rest @ ..] => {
            let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        }
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn utf16_units(bytes: &[u8]) -> Vec<u16> {
    bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
}

fn unescape(quoted: &str) -> Option<String> {
    let inner = quoted.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push(chars.next()?);
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// `"name"=...` or `@=...` -> (name, rest).
fn split_value_line(line: &str) -> Option<(String, &str)> {
    if let Some(rest) = line.strip_prefix("@=") {
        return Some((String::new(), rest));
    }
    let body = line.strip_prefix('"')?;
    let mut escaped = false;
    for (i, c) in body.char_indices() {
        match c {
            '\\' if !escaped => escaped = true,
            '"' if !escaped => {
                let name = unescape(&format!("\"{}\"", &body[..i]))?;
                return Some((name, body[i + 1..].strip_prefix('=')?));
            }
            _ => escaped = false,
        }
    }
    None
}

fn parse_data(data: &str) -> Option<RegistryData> {
    if let Some(text) = data.strip_prefix('"') {
        return unescape(&format!("\"{text}")).map(RegistryData::String);
    }
    if let Some(hex) = data.strip_prefix("dword:") {
        return u32::from_str_radix(hex.trim(), 16).ok().map(RegistryData::Dword);
    }
    let (kind, hex) = if let Some(h) = data.strip_prefix("hex:") {
        (None, h)
    } else {
        let rest = data.strip_prefix("hex(")?;
        let (kind, h) = rest.split_once("):")?;
        (Some(kind), h)
    };
    let bytes: Option<Vec<u8>> = hex
        .split(',')
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(|b| u8::from_str_radix(b, 16).ok())
        .collect();
    let bytes = bytes?;
    match kind {
        None => Some(RegistryData::Binary(bytes.iter().map(|b| format!("{b:02x}")).collect())),
        Some("2") => Some(RegistryData::ExpandString(String::from_utf16_lossy(&utf16_units(&bytes)).trim_end_matches('\0').to_string())),
        Some("7") => {
            let text = String::from_utf16_lossy(&utf16_units(&bytes));
            Some(RegistryData::MultiString(text.split('\0').filter(|p| !p.is_empty()).map(String::from).collect()))
        }
        Some("b") => <[u8; 8]>::try_from(bytes.as_slice()).ok().map(|b| RegistryData::Qword(u64::from_le_bytes(b))),
        _ => None, // REG_NONE, big-endian and resource types are not carried over
    }
}

/// Entries of a `.reg` file. Keys outside `HKCU\Software`, keys [`normalize_key`] refuses and values
/// that fail [`validate_value`] are dropped, so what comes out is always restorable.
pub fn parse_reg_file(text: &str) -> Vec<RegistryEntry> {
    // A long `hex:` value continues on the next line after a trailing backslash.
    let mut lines: Vec<String> = Vec::new();
    let mut carry: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        match carry.take() {
            Some(mut head) => {
                head.push_str(line);
                if head.ends_with('\\') {
                    head.pop();
                    carry = Some(head);
                } else {
                    lines.push(head);
                }
            }
            None if line.starts_with('"') || line.starts_with('@') => {
                if line.ends_with('\\') && line.contains("hex") {
                    carry = Some(line[..line.len() - 1].to_string());
                } else {
                    lines.push(line.to_string());
                }
            }
            None => lines.push(line.to_string()),
        }
    }

    let mut entries: Vec<RegistryEntry> = Vec::new();
    let mut current: Option<RegistryEntry> = None;
    let flush = |current: &mut Option<RegistryEntry>, entries: &mut Vec<RegistryEntry>| {
        if let Some(e) = current.take() {
            if !e.values.is_empty() {
                entries.push(e);
            }
        }
    };
    for line in &lines {
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            flush(&mut current, &mut entries);
            let key = header
                .strip_prefix("HKEY_CURRENT_USER\\")
                .map(|rest| format!("HKCU\\{rest}"))
                .unwrap_or_else(|| header.to_string());
            current = normalize_key(&key).ok().map(|_| RegistryEntry { key, values: Vec::new() });
            continue;
        }
        let Some(entry) = current.as_mut() else { continue };
        let Some((name, data)) = split_value_line(line) else { continue };
        let Some(data) = parse_data(data.trim()) else { continue };
        let value = RegistryValue { name, data };
        if validate_value(&value).is_ok() {
            entry.values.push(value);
        }
    }
    flush(&mut current, &mut entries);
    entries
}

/// Captures the registry settings of the apps in `winget_ids` (see `appdata_map::registry_keys`).
/// Returns the entries and a note for every key that could not be read.
pub fn capture(reader: &dyn RegistryReader, winget_ids: &[&str]) -> (Vec<RegistryEntry>, Vec<String>) {
    let mut entries: Vec<RegistryEntry> = Vec::new();
    let mut notes = Vec::new();
    let mut keys: Vec<&str> = winget_ids.iter().flat_map(|id| crate::scanner::appdata_map::registry_keys(id).iter().copied()).collect();
    keys.sort_by_key(|k| k.to_lowercase());
    keys.dedup_by_key(|k| k.to_lowercase());
    let mut total = 0usize;
    for key in keys {
        match reader.export_key(key) {
            Ok(None) => {}
            Ok(Some(text)) => {
                for e in parse_reg_file(&text) {
                    if entries.iter().any(|x| x.key.eq_ignore_ascii_case(&e.key)) {
                        continue;
                    }
                    total += e.values.len();
                    entries.push(e);
                }
                if total > MAX_VALUES_PER_APP {
                    notes.push(format!("{key} holds more than {MAX_VALUES_PER_APP} values; its registry settings were not recorded"));
                    entries.retain(|e| !e.key.to_lowercase().starts_with(&key.to_lowercase()));
                    total = entries.iter().map(|e| e.values.len()).sum();
                }
            }
            Err(e) => notes.push(format!("registry settings of {key} were not recorded: {e}")),
        }
    }
    (entries, notes)
}

#[cfg(test)]
pub mod mock {
    use std::cell::RefCell;

    use super::*;

    /// Canned `.reg` text per key, instead of running `reg export`.
    #[derive(Default)]
    pub struct MockReader {
        pub exports: Vec<(String, String)>,
        pub fail: bool,
    }

    impl RegistryReader for MockReader {
        fn export_key(&self, key: &str) -> Result<Option<String>, String> {
            if self.fail {
                return Err("access denied".into());
            }
            Ok(self.exports.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, t)| t.clone()))
        }
    }

    /// Records writes instead of touching the registry.
    #[derive(Default)]
    pub struct MockRegistry {
        pub writes: RefCell<Vec<(String, RegistryValue)>>,
        pub fail_on: Option<String>,
    }

    impl RegistryOps for MockRegistry {
        fn set_value(&self, subkey: &str, value: &RegistryValue) -> Result<(), String> {
            if self.fail_on.as_deref() == Some(value.name.as_str()) {
                return Err("access denied".into());
            }
            self.writes.borrow_mut().push((subkey.to_string(), value.clone()));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn val(name: &str, data: RegistryData) -> RegistryValue {
        RegistryValue { name: name.into(), data }
    }

    #[test]
    fn only_hkcu_software_is_accepted() {
        assert_eq!(normalize_key(r"HKCU\Software\Vendor\App").unwrap(), r"Software\Vendor\App");
        assert_eq!(normalize_key(r"hkey_current_user\SOFTWARE\Vendor").unwrap(), r"SOFTWARE\Vendor");
        for bad in [
            r"HKLM\Software\Vendor",
            r"HKEY_LOCAL_MACHINE\Software\X",
            r"HKCU\Environment",
            r"HKCU\Software",
            r"HKCU\Console\x",
            r"HKCU\Software\..\Environment",
            r"HKCU\Software\\x",
            r"HKU\.DEFAULT\Software\x",
            "Software\\x",
            "nonsense",
        ] {
            assert!(normalize_key(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn keys_that_start_programs_or_set_policy_are_refused() {
        for bad in [
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            r"HKCU\Software\microsoft\windows\currentversion\RUNONCE",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Policies\Explorer",
            r"HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon",
            r"HKCU\Software\Microsoft\Windows NT\CurrentVersion\Windows",
            r"HKCU\Software\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\notepad.exe",
            r"HKCU\Software\Policies\Microsoft",
            r"HKCU\Software\Classes\.txt\shell",
            r"HKCU\Software\Microsoft\Command Processor",
        ] {
            let err = normalize_key(bad).unwrap_err();
            assert!(err.contains("refused"), "{bad}: {err}");
        }
        // Neighbours with a similar prefix are fine.
        assert!(normalize_key(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced").is_ok());
        assert!(normalize_key(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Runner").is_ok());
        assert!(normalize_key(r"HKCU\Software\Microsoft\Windows NT\CurrentVersion\Windows Messaging").is_ok());
    }

    #[test]
    fn manifest_json_round_trips_every_value_type() {
        let json = r#"[{"key":"HKCU\\Software\\Acme","values":[
            {"name":"Greeting","type":"string","data":"hi"},
            {"name":"Path","type":"expand_string","data":"%APPDATA%\\x"},
            {"name":"Count","type":"dword","data":7},
            {"name":"Big","type":"qword","data":5000000000},
            {"name":"List","type":"multi_string","data":["a","b"]},
            {"name":"Blob","type":"binary","data":"00ff10"},
            {"name":"","type":"string","data":"default"}]}]"#;
        let entries: Vec<RegistryEntry> = serde_json::from_str(json).unwrap();
        assert_eq!(entries[0].values.len(), 7);
        assert_eq!(entries[0].values[2].data, RegistryData::Dword(7));
        assert_eq!(entries[0].values[3].data, RegistryData::Qword(5_000_000_000));
        let back: Vec<RegistryEntry> = serde_json::from_str(&serde_json::to_string(&entries).unwrap()).unwrap();
        assert_eq!(back, entries);
        assert!(normalize_key(&entries[0].key).is_ok());
        assert!(entries[0].values.iter().all(|v| validate_value(v).is_ok()));
    }

    #[test]
    fn malformed_values_are_refused() {
        for bad in [
            val("a", RegistryData::Binary("zz".into())),
            val("b", RegistryData::Binary("abc".into())),
            val("c", RegistryData::String("x\0y".into())),
            val("d", RegistryData::MultiString(vec!["ok".into(), String::new()])),
            val("e\0", RegistryData::Dword(1)),
            val(&"n".repeat(300), RegistryData::Dword(1)),
        ] {
            assert!(validate_value(&bad).is_err(), "{bad:?}");
        }
        assert!(validate_value(&val("", RegistryData::Binary(String::new()))).is_ok());
    }

    #[test]
    fn reg_add_commands_are_argument_lists() {
        let a = reg_add_args(r"Software\Acme", &val("Count", RegistryData::Dword(7))).unwrap();
        assert_eq!(a, ["add", r"HKCU\Software\Acme", "/v", "Count", "/t", "REG_DWORD", "/d", "7", "/f"]);
        let d = reg_add_args(r"Software\Acme", &val("", RegistryData::String("x & y".into()))).unwrap();
        assert_eq!(d, ["add", r"HKCU\Software\Acme", "/ve", "/t", "REG_SZ", "/d", "x & y", "/f"]);
        let m = reg_add_args(r"Software\Acme", &val("L", RegistryData::MultiString(vec!["a".into(), "b".into()]))).unwrap();
        assert_eq!(&m[4..], ["/t", "REG_MULTI_SZ", "/d", r"a\0b", "/f", "/s", r"\0"]);
        assert_eq!(reg_add_args(r"Software\Acme", &val("B", RegistryData::Binary("00FF".into()))).unwrap()[7], "00ff");
        assert!(reg_add_args(r"Software\Acme", &val("B", RegistryData::Binary("0".into()))).is_err());
    }

    const SAMPLE_REG: &str = "Windows Registry Editor Version 5.00\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\7-Zip]\r\n\
\"Lang\"=\"en\"\r\n\
\"Path\"=\"C:\\\\Program Files\\\\7-Zip\"\r\n\
@=\"default text\"\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\7-Zip\\FM]\r\n\
\"Panels\"=dword:0000000a\r\n\
\"Big\"=hex(b):00,00,00,00,01,00,00,00\r\n\
\"Order\"=hex:01,02,\\\r\n  ff,10\r\n\
\"Env\"=hex(2):25,00,41,00,50,00,50,00,25,00,00,00\r\n\
\"List\"=hex(7):61,00,00,00,62,00,00,00,00,00\r\n\
\"Weird\"=hex(0):01\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Run]\r\n\
\"x\"=dword:00000001\r\n\r\n\
[HKEY_LOCAL_MACHINE\\Software\\7-Zip]\r\n\
\"y\"=dword:00000001\r\n";

    #[test]
    fn a_reg_export_becomes_restorable_entries() {
        let entries = parse_reg_file(SAMPLE_REG);
        let keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, [r"HKCU\Software\7-Zip", r"HKCU\Software\7-Zip\FM"]);

        let top = &entries[0].values;
        assert_eq!(top[0], val("Lang", RegistryData::String("en".into())));
        assert_eq!(top[1], val("Path", RegistryData::String(r"C:\Program Files\7-Zip".into())));
        assert_eq!(top[2], val("", RegistryData::String("default text".into())));

        let fm: Vec<(&str, &RegistryData)> = entries[1].values.iter().map(|v| (v.name.as_str(), &v.data)).collect();
        assert_eq!(fm[0], ("Panels", &RegistryData::Dword(10)));
        assert_eq!(fm[1], ("Big", &RegistryData::Qword(1 << 32)));
        assert_eq!(fm[2], ("Order", &RegistryData::Binary("010 2ff10".replace(' ', ""))), "a hex value continued on the next line");
        assert_eq!(fm[3], ("Env", &RegistryData::ExpandString("%APP%".into())));
        assert_eq!(fm[4], ("List", &RegistryData::MultiString(vec!["a".into(), "b".into()])));
        assert_eq!(fm.len(), 5, "REG_NONE is not carried over");
        // Everything that came out is something restore would accept.
        assert!(entries.iter().all(|e| normalize_key(&e.key).is_ok() && e.values.iter().all(|v| validate_value(v).is_ok())));
    }

    #[test]
    fn utf16_exports_are_decoded() {
        let text = "Windows Registry Editor Version 5.00\r\n[HKEY_CURRENT_USER\\Software\\Acme]\r\n\"Name\"=\"Çay\"\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let entries = parse_reg_file(&decode_reg_file(&bytes));
        assert_eq!(entries[0].values[0], val("Name", RegistryData::String("Çay".into())));
    }

    #[test]
    fn capture_reads_only_the_keys_the_rules_name_and_reports_failures() {
        use super::mock::MockReader;
        let reader = MockReader { exports: vec![(r"HKCU\Software\7-Zip".into(), SAMPLE_REG.into())], fail: false };
        // 7-Zip has a rule; Git and an unknown id have none; a repeated id is read once.
        let (entries, notes) = capture(&reader, &["7zip.7zip", "Git.Git", "Unknown.App", "7zip.7zip"]);
        assert!(notes.is_empty() && entries.len() == 2, "{notes:?} {entries:?}");
        // VLC has a rule but the key does not exist: not an error, nothing recorded.
        let (entries, notes) = capture(&reader, &["VideoLAN.VLC"]);
        assert!(entries.is_empty() && notes.is_empty());
        // A reader failure is a note, never a failed backup.
        let (entries, notes) = capture(&MockReader { fail: true, ..Default::default() }, &["7zip.7zip"]);
        assert!(entries.is_empty() && notes[0].contains("7-Zip") && notes[0].contains("access denied"));
        // No app, no reads.
        assert!(capture(&reader, &[]).0.is_empty());
    }

    #[test]
    fn every_key_in_the_rules_is_allowed_by_the_restore_rules() {
        for id in ["7zip.7zip", "VideoLAN.VLC"] {
            let keys = crate::scanner::appdata_map::registry_keys(id);
            assert!(!keys.is_empty(), "{id}");
            assert!(keys.iter().all(|k| normalize_key(k).is_ok()), "{id}");
        }
        assert!(crate::scanner::appdata_map::registry_keys("Git.Git").is_empty());
    }
}
