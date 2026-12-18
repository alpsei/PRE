//! Windows Registry scan of the `Uninstall` keys under HKLM (64- and 32-bit views) and HKCU.

use std::collections::HashSet;

use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};

use super::appdata_map;
use crate::models::{InstalledApp, RegistryHive};

const UNINSTALL_PATH: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";

/// Hive + registry view. The 32-bit view of HKLM is what lives under `WOW6432Node`.
const SOURCES: &[(RegistryHive, u32)] = &[
    (RegistryHive::Hklm, KEY_WOW64_64KEY),
    (RegistryHive::Hklm, KEY_WOW64_32KEY),
    (RegistryHive::Hkcu, KEY_WOW64_64KEY),
];

/// `ReleaseType` values used by patches rather than standalone apps.
const PATCH_RELEASE_TYPES: &[&str] = &["Update", "Hotfix", "Security Update", "Update Rollup"];

pub fn scan_uninstall_keys() -> Result<Vec<InstalledApp>, String> {
    let mut apps = Vec::new();
    let mut seen = HashSet::new();

    for &(hive, view) in SOURCES {
        let root = RegKey::predef(match hive {
            RegistryHive::Hklm => HKEY_LOCAL_MACHINE,
            RegistryHive::Hkcu => HKEY_CURRENT_USER,
            RegistryHive::None => continue, // a Linux package: not in SOURCES
        });
        let Ok(uninstall) = root.open_subkey_with_flags(UNINSTALL_PATH, KEY_READ | view) else {
            continue;
        };
        for key_name in uninstall.enum_keys().filter_map(Result::ok) {
            let Ok(entry) = uninstall.open_subkey_with_flags(&key_name, KEY_READ | view) else {
                continue;
            };
            let Some(app) = read_entry(&entry, hive, key_name) else {
                continue;
            };
            // The same product can show up in both HKLM views.
            if seen.insert((app.name.to_lowercase(), app.version.clone())) {
                apps.push(app);
            }
        }
    }

    apps.sort_by_key(|app| app.name.to_lowercase());
    Ok(apps)
}

fn read_entry(key: &RegKey, hive: RegistryHive, registry_key: String) -> Option<InstalledApp> {
    let name = string_value(key, "DisplayName")?;
    if is_hidden(key) {
        return None;
    }
    let rule = appdata_map::find_rule(&name);
    let winget_id = rule.map(|r| r.winget_id.to_string());
    let (install_source, alt) = crate::pkgsource::resolve(winget_id.as_deref(), &name);
    Some(InstalledApp {
        version: string_value(key, "DisplayVersion"),
        publisher: string_value(key, "Publisher"),
        install_location: string_value(key, "InstallLocation"),
        estimated_size_bytes: key
            .get_value::<u32, _>("EstimatedSize")
            .ok()
            .map(|kb| u64::from(kb) * 1024),
        hive,
        registry_key,
        winget_id,
        install_source,
        scoop_id: alt.scoop,
        choco_id: alt.choco,
        package_id: None,
        profile_paths: rule
            .map(|r| r.paths.iter().map(|p| p.to_profile_path()).collect())
            .unwrap_or_default(),
        name,
    })
}

/// Entries Windows itself hides from "Apps & features": system components, patches and child entries.
fn is_hidden(key: &RegKey) -> bool {
    key.get_value::<u32, _>("SystemComponent").is_ok_and(|v| v == 1)
        || string_value(key, "ParentKeyName").is_some()
        || string_value(key, "ReleaseType").is_some_and(|t| PATCH_RELEASE_TYPES.contains(&t.as_str()))
}

fn string_value(key: &RegKey, name: &str) -> Option<String> {
    key.get_value::<String, _>(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}
