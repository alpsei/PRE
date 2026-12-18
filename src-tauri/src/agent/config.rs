//! The agent's settings: where the model runs and how to reach it. Stored per user as JSON.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::endpoint;

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434/v1";
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;
const MAX_TIMEOUT_SECS: u64 = 600;
/// What the form shows in place of a saved key. Never the key itself.
pub const KEY_MASK: &str = "••••••••";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub timeout_secs: u64,
    /// Explicit opt-in for a model server that is not on this computer.
    pub allow_remote: bool,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self { base_url: DEFAULT_BASE_URL.into(), model: String::new(), api_key: None, timeout_secs: DEFAULT_TIMEOUT_SECS, allow_remote: false }
    }
}

// The key must never reach a log or an error message through `{:?}`.
impl fmt::Debug for AgentConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentConfig")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| KEY_MASK))
            .field("timeout_secs", &self.timeout_secs)
            .field("allow_remote", &self.allow_remote)
            .finish()
    }
}

impl AgentConfig {
    /// Checks the whole configuration and returns the endpoint it describes.
    pub fn validate(&self) -> Result<endpoint::Endpoint, String> {
        if self.model.len() > 200 || self.model.chars().any(char::is_control) {
            return Err("The model name is not valid".into());
        }
        if !(1..=MAX_TIMEOUT_SECS).contains(&self.timeout_secs) {
            return Err(format!("The time limit must be between 1 and {MAX_TIMEOUT_SECS} seconds"));
        }
        // The key goes into a header: a line break in it would let it add headers of its own.
        if self.api_key.as_deref().is_some_and(|k| k.len() > 500 || k.chars().any(|c| c.is_control())) {
            return Err("The API key contains characters that are not allowed".into());
        }
        endpoint::parse(&self.base_url, self.allow_remote)
    }

    /// The form's view: the key is replaced by a mask.
    pub fn masked(&self) -> AgentConfig {
        AgentConfig { api_key: self.api_key.as_ref().filter(|k| !k.is_empty()).map(|_| KEY_MASK.to_string()), ..self.clone() }
    }
}

/// What the form sends. `api_key`: absent or the mask keeps the saved key, empty removes it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AgentConfigInput {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub timeout_secs: u64,
    pub allow_remote: bool,
}

impl AgentConfigInput {
    pub fn apply(self, saved: &AgentConfig) -> AgentConfig {
        let api_key = match self.api_key.as_deref() {
            None | Some(KEY_MASK) => saved.api_key.clone(),
            Some("") => None,
            Some(k) => Some(k.trim().to_string()),
        };
        AgentConfig {
            base_url: self.base_url.trim().to_string(),
            model: self.model.trim().to_string(),
            api_key,
            timeout_secs: if self.timeout_secs == 0 { DEFAULT_TIMEOUT_SECS } else { self.timeout_secs },
            allow_remote: self.allow_remote,
        }
    }
}

/// `<config dir>/PRE/agent.json`; `None` when the user's folders cannot be found.
pub fn config_path() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(windows) {
        var("APPDATA")?
    } else {
        var("XDG_CONFIG_HOME").filter(|p| p.is_absolute()).or_else(|| var("HOME").map(|h| h.join(".config")))?
    };
    Some(base.join("PRE").join("agent.json"))
}

/// A missing or unreadable file means the defaults; a corrupt one is reported by `load_from`.
pub fn load_from(path: &Path) -> Result<AgentConfig, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{} is not valid: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AgentConfig::default()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Writes through a temporary file so a crash never leaves half a configuration.
pub fn save_to(path: &Path, cfg: &AgentConfig) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The file may hold an API key: owner only.
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("cannot replace {}: {e}", path.display()))
}

pub fn load() -> Result<AgentConfig, String> {
    match config_path() {
        Some(p) => load_from(&p),
        None => Ok(AgentConfig::default()),
    }
}

pub fn save(cfg: &AgentConfig) -> Result<(), String> {
    cfg.validate()?;
    save_to(&config_path().ok_or("The settings folder of this user could not be found")?, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_point_at_the_local_ollama_and_validate() {
        let c = AgentConfig::default();
        assert_eq!((c.base_url.as_str(), c.timeout_secs, c.allow_remote, c.api_key.is_none()), ("http://127.0.0.1:11434/v1", 60, false, true));
        assert!(c.validate().is_ok());
    }

    #[test]
    fn invalid_settings_are_refused_with_a_reason() {
        let bad = |f: &dyn Fn(&mut AgentConfig)| {
            let mut c = AgentConfig::default();
            f(&mut c);
            c.validate().unwrap_err()
        };
        assert!(bad(&|c| c.base_url = "http://example.com/v1".into()).contains("not a local address"));
        assert!(bad(&|c| c.timeout_secs = 0).contains("time limit"));
        assert!(bad(&|c| c.timeout_secs = 100_000).contains("time limit"));
        assert!(bad(&|c| c.api_key = Some("k\r\nX-Evil: 1".into())).contains("API key"));
        assert!(bad(&|c| c.model = "a\nb".into()).contains("model"));
        let mut remote = AgentConfig { base_url: "http://10.1.1.1:8080/v1".into(), ..Default::default() };
        assert!(remote.validate().is_err());
        remote.allow_remote = true;
        assert!(remote.validate().is_ok());
    }

    #[test]
    fn the_api_key_never_shows_in_debug_output_or_the_masked_view() {
        let c = AgentConfig { api_key: Some("sk-secret-123".into()), ..Default::default() };
        assert!(!format!("{c:?}").contains("secret"));
        assert_eq!(c.masked().api_key.as_deref(), Some(KEY_MASK));
        assert_eq!(AgentConfig::default().masked().api_key, None);
        assert!(!serde_json::to_string(&c.masked()).unwrap().contains("secret"));
    }

    #[test]
    fn saving_the_form_keeps_clears_or_replaces_the_key() {
        let saved = AgentConfig { api_key: Some("old".into()), ..Default::default() };
        let input = |key: Option<&str>| AgentConfigInput { base_url: " http://127.0.0.1:1/v1 ".into(), model: " m ".into(), api_key: key.map(String::from), timeout_secs: 0, allow_remote: false };
        assert_eq!(input(None).apply(&saved).api_key.as_deref(), Some("old"));
        assert_eq!(input(Some(KEY_MASK)).apply(&saved).api_key.as_deref(), Some("old"));
        assert_eq!(input(Some("")).apply(&saved).api_key, None);
        let new = input(Some(" new ")).apply(&saved);
        assert_eq!((new.api_key.as_deref(), new.model.as_str(), new.base_url.as_str(), new.timeout_secs), (Some("new"), "m", "http://127.0.0.1:1/v1", 60));
    }

    #[test]
    fn settings_round_trip_through_a_file_and_old_files_get_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("PRE").join("agent.json");
        assert_eq!(load_from(&path).unwrap(), AgentConfig::default(), "no file yet");
        let c = AgentConfig { model: "qwen2.5:7b".into(), api_key: Some("k".into()), timeout_secs: 90, ..Default::default() };
        save_to(&path, &c).unwrap();
        assert_eq!(load_from(&path).unwrap(), c);
        assert!(!path.with_extension("json.tmp").exists());
        std::fs::write(&path, r#"{"model":"x"}"#).unwrap();
        let partial = load_from(&path).unwrap();
        assert_eq!((partial.model.as_str(), partial.base_url.as_str()), ("x", DEFAULT_BASE_URL));
        std::fs::write(&path, "{nope").unwrap();
        assert!(load_from(&path).unwrap_err().contains("not valid"));
    }
}
