//! Deterministic mapping from known apps to winget ids and profile locations (ADL-0003).
//!
//! Rules match on the registry `DisplayName`. The first matching rule wins, so more
//! specific names (e.g. "... Community Edition", "... Insiders") come before broader prefixes.

use std::path::PathBuf;

use crate::models::ProfilePath;

#[derive(Debug, Clone, Copy)]
pub enum NameMatch {
    Exact(&'static str),
    Prefix(&'static str),
}

impl NameMatch {
    fn matches(self, display_name: &str) -> bool {
        match self {
            NameMatch::Exact(s) => display_name.eq_ignore_ascii_case(s),
            NameMatch::Prefix(s) => display_name
                .get(..s.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(s)),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum KnownFolder {
    AppData,
    LocalAppData,
    UserProfile,
}

impl KnownFolder {
    fn env_var(self) -> &'static str {
        match self {
            KnownFolder::AppData => "APPDATA",
            KnownFolder::LocalAppData => "LOCALAPPDATA",
            KnownFolder::UserProfile => "USERPROFILE",
        }
    }
}

#[derive(Debug)]
pub struct PathRule {
    pub base: KnownFolder,
    /// Relative to `base`; may point at a directory or a single file.
    pub relative: &'static str,
    pub excludes: &'static [&'static str],
}

impl PathRule {
    pub fn template(&self) -> String {
        format!("%{}%\\{}", self.base.env_var(), self.relative)
    }

    pub fn resolve(&self) -> Option<PathBuf> {
        std::env::var_os(self.base.env_var()).map(|base| PathBuf::from(base).join(self.relative))
    }

    pub fn to_profile_path(&self) -> ProfilePath {
        let resolved = self.resolve();
        ProfilePath {
            template: self.template(),
            exists: resolved.as_ref().is_some_and(|p| p.exists()),
            resolved: resolved.map(|p| p.to_string_lossy().into_owned()),
            excludes: self.excludes.iter().map(|s| s.to_string()).collect(),
        }
    }
}

#[derive(Debug)]
pub struct AppRule {
    pub winget_id: &'static str,
    pub names: &'static [NameMatch],
    pub paths: &'static [PathRule],
}

/// `HKCU\Software` keys that hold an app's own settings, by winget id. Only plain per-user keys:
/// `registry::normalize_key` still vets every key (and every value) before it is stored or restored.
const REGISTRY_KEYS: &[(&str, &[&str])] = &[
    ("7zip.7zip", &[r"HKCU\Software\7-Zip"]),
    ("VideoLAN.VLC", &[r"HKCU\Software\VideoLAN\VLC"]),
];

/// The registry keys to capture for `winget_id` (empty for most apps, which keep settings in files).
pub fn registry_keys(winget_id: &str) -> &'static [&'static str] {
    REGISTRY_KEYS.iter().find(|(id, _)| id.eq_ignore_ascii_case(winget_id)).map_or(&[], |(_, keys)| *keys)
}

pub fn find_rule(display_name: &str) -> Option<&'static AppRule> {
    let name = display_name.trim();
    RULES
        .iter()
        .find(|rule| rule.names.iter().any(|m| m.matches(name)))
}

use KnownFolder::{AppData, LocalAppData, UserProfile};
use NameMatch::{Exact, Prefix};

/// Regenerated caches inside Chromium `User Data` profiles.
const CHROMIUM_EXCLUDES: &[&str] = &[
    "Cache",
    "Code Cache",
    "GPUCache",
    "CacheStorage",
    "ScriptCache",
    "ShaderCache",
    "GrShaderCache",
    "GraphiteDawnCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "Crashpad",
    "Crash Reports",
    "BrowserMetrics",
    "blob_storage",
    "component_crx_cache",
    "extensions_crx_cache",
    "Safe Browsing",
    "optimization_guide_model_store",
    "OnDeviceHeadSuggestModel",
    "screen_ai",
];

/// Regenerated caches inside Electron app data folders.
const ELECTRON_EXCLUDES: &[&str] = &[
    "Cache",
    "Code Cache",
    "GPUCache",
    "CacheStorage",
    "ScriptCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "Crashpad",
    "blob_storage",
    "logs",
];

/// All JetBrains IDEs keep per-version settings under `%APPDATA%\JetBrains`;
/// caches and indexes live in `%LOCALAPPDATA%` and are not backed up.
const JETBRAINS_PATHS: &[PathRule] = &[PathRule {
    base: AppData,
    relative: "JetBrains",
    excludes: &["log"],
}];

const VSCODE_EXCLUDES: &[&str] = &["workspaceStorage", "History", "CachedData", "logs"];

pub const RULES: &[AppRule] = &[
    AppRule {
        winget_id: "Microsoft.VisualStudioCode.Insiders",
        names: &[Prefix("Microsoft Visual Studio Code Insiders")],
        paths: &[PathRule { base: AppData, relative: r"Code - Insiders\User", excludes: VSCODE_EXCLUDES }],
    },
    AppRule {
        winget_id: "Microsoft.VisualStudioCode",
        names: &[Prefix("Microsoft Visual Studio Code")],
        paths: &[PathRule { base: AppData, relative: r"Code\User", excludes: VSCODE_EXCLUDES }],
    },
    AppRule {
        winget_id: "Brave.Brave",
        names: &[Exact("Brave")],
        paths: &[PathRule {
            base: LocalAppData,
            relative: r"BraveSoftware\Brave-Browser\User Data",
            excludes: CHROMIUM_EXCLUDES,
        }],
    },
    AppRule {
        winget_id: "Google.Chrome",
        names: &[Exact("Google Chrome")],
        paths: &[PathRule { base: LocalAppData, relative: r"Google\Chrome\User Data", excludes: CHROMIUM_EXCLUDES }],
    },
    AppRule {
        winget_id: "Microsoft.Edge",
        names: &[Exact("Microsoft Edge")],
        paths: &[PathRule { base: LocalAppData, relative: r"Microsoft\Edge\User Data", excludes: CHROMIUM_EXCLUDES }],
    },
    AppRule {
        winget_id: "Mozilla.Firefox",
        names: &[Prefix("Mozilla Firefox")],
        paths: &[PathRule {
            base: AppData,
            relative: r"Mozilla\Firefox",
            excludes: &["Crash Reports", "Pending Pings", "crashes", "minidumps", "datareporting", "saved-telemetry-pings"],
        }],
    },
    AppRule {
        winget_id: "Discord.Discord",
        names: &[Exact("Discord")],
        paths: &[PathRule { base: AppData, relative: "discord", excludes: ELECTRON_EXCLUDES }],
    },
    AppRule {
        winget_id: "SlackTechnologies.Slack",
        names: &[Exact("Slack")],
        paths: &[PathRule { base: AppData, relative: "Slack", excludes: ELECTRON_EXCLUDES }],
    },
    AppRule {
        winget_id: "Telegram.TelegramDesktop",
        names: &[Prefix("Telegram Desktop")],
        // `user_data` is the downloaded media cache.
        paths: &[PathRule { base: AppData, relative: r"Telegram Desktop\tdata", excludes: &["user_data", "emoji", "dumps"] }],
    },
    AppRule {
        winget_id: "Git.Git",
        names: &[Exact("Git"), Prefix("Git version ")],
        paths: &[PathRule { base: UserProfile, relative: ".gitconfig", excludes: &[] }],
    },
    AppRule {
        winget_id: "JetBrains.IntelliJIDEA.Community",
        names: &[Prefix("IntelliJ IDEA Community Edition")],
        paths: JETBRAINS_PATHS,
    },
    AppRule {
        winget_id: "JetBrains.IntelliJIDEA.Ultimate",
        names: &[Prefix("IntelliJ IDEA")],
        paths: JETBRAINS_PATHS,
    },
    AppRule {
        winget_id: "JetBrains.PyCharm.Community",
        names: &[Prefix("PyCharm Community Edition")],
        paths: JETBRAINS_PATHS,
    },
    AppRule {
        winget_id: "JetBrains.PyCharm.Professional",
        names: &[Prefix("PyCharm")],
        paths: JETBRAINS_PATHS,
    },
    AppRule { winget_id: "JetBrains.WebStorm", names: &[Prefix("WebStorm")], paths: JETBRAINS_PATHS },
    AppRule { winget_id: "JetBrains.Rider", names: &[Prefix("JetBrains Rider")], paths: JETBRAINS_PATHS },
    AppRule { winget_id: "JetBrains.CLion", names: &[Prefix("CLion")], paths: JETBRAINS_PATHS },
    AppRule { winget_id: "JetBrains.GoLand", names: &[Prefix("GoLand")], paths: JETBRAINS_PATHS },
    AppRule {
        winget_id: "Notepad++.Notepad++",
        names: &[Prefix("Notepad++")],
        paths: &[PathRule { base: AppData, relative: "Notepad++", excludes: &[] }],
    },
    AppRule {
        winget_id: "OBSProject.OBSStudio",
        names: &[Prefix("OBS Studio")],
        paths: &[PathRule {
            base: AppData,
            relative: "obs-studio",
            excludes: &["logs", "crashes", "updates", "profiler_data"],
        }],
    },
    AppRule {
        winget_id: "Microsoft.PowerToys",
        names: &[Prefix("PowerToys")],
        paths: &[PathRule { base: LocalAppData, relative: r"Microsoft\PowerToys", excludes: &["Logs", "Updates"] }],
    },
    AppRule {
        winget_id: "VideoLAN.VLC",
        names: &[Prefix("VLC media player")],
        paths: &[PathRule { base: AppData, relative: "vlc", excludes: &["art"] }],
    },
    // Reinstall-only: no profile worth backing up.
    AppRule { winget_id: "7zip.7zip", names: &[Prefix("7-Zip")], paths: &[] },
    // "Notion" (older installers) or "Notion 7.x". Not a bare "Notion" prefix: that would also match
    // "Notion Calendar", which is a different package.
    AppRule { winget_id: "Notion.Notion", names: &[Exact("Notion"), Prefix("Notion 7")], paths: &[] },
];

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> Option<&'static str> {
        find_rule(name).map(|r| r.winget_id)
    }

    #[test]
    fn notion_resolves_but_notion_calendar_does_not() {
        assert_eq!(id("Notion"), Some("Notion.Notion"));
        assert_eq!(id("Notion 7.2.0"), Some("Notion.Notion"));
        assert_eq!(id("Notion Calendar"), None);
    }

    #[test]
    fn specific_names_win_over_prefixes() {
        assert_eq!(id("Microsoft Visual Studio Code (User)"), Some("Microsoft.VisualStudioCode"));
        assert_eq!(id("Microsoft Visual Studio Code Insiders (User)"), Some("Microsoft.VisualStudioCode.Insiders"));
        assert_eq!(id("IntelliJ IDEA Community Edition 2024.2"), Some("JetBrains.IntelliJIDEA.Community"));
        assert_eq!(id("IntelliJ IDEA 2024.2.1"), Some("JetBrains.IntelliJIDEA.Ultimate"));
        assert_eq!(id("PyCharm Community Edition 2024.1"), Some("JetBrains.PyCharm.Community"));
    }

    #[test]
    fn similar_names_do_not_match() {
        assert_eq!(id("Microsoft Edge WebView2 Runtime"), None);
        assert_eq!(id("Microsoft Edge Update"), None);
        assert_eq!(id("GitHub Desktop"), None);
        assert_eq!(id("Google Chrome Beta"), None);
    }

    #[test]
    fn matching_is_case_insensitive_and_trimmed() {
        assert_eq!(id("  google chrome "), Some("Google.Chrome"));
        assert_eq!(id("Git version 2.47.0"), Some("Git.Git"));
    }

    #[test]
    fn winget_ids_are_unique() {
        let mut ids: Vec<_> = RULES.iter().map(|r| r.winget_id).collect();
        ids.sort_unstable();
        let before = ids.len();
        ids.dedup();
        assert_eq!(before, ids.len());
    }

    #[test]
    fn template_uses_env_var_syntax() {
        let rule = find_rule("Brave").unwrap();
        assert_eq!(rule.paths[0].template(), r"%LOCALAPPDATA%\BraveSoftware\Brave-Browser\User Data");
        assert!(rule.paths[0].excludes.contains(&"Code Cache"));
    }
}
