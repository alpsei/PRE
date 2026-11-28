//! VS Code extensions travel as a list of ids, never as the extension folders (those hold
//! OS-specific native code, see `paths.rs`). The list comes from `code --list-extensions` or
//! from `extensions.json`; on the new machine each id is installed with the editor's CLI.
//!
//! Pure functions. The install commands are returned as argument lists (never a shell string),
//! and every id is validated first.

use serde_json::Value;

/// `publisher.name` as used by the marketplace.
pub fn valid_extension_id(id: &str) -> bool {
    let Some((publisher, name)) = id.split_once('.') else { return false };
    let part_ok = |s: &str| {
        !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) && !s.starts_with(['-', '.'])
    };
    part_ok(publisher) && part_ok(name) && !publisher.contains('.')
}

/// Output of `code --list-extensions`: one id per line. Invalid lines are returned separately.
pub fn parse_list_output(text: &str) -> (Vec<String>, Vec<String>) {
    let (mut ids, mut rejected) = (Vec::new(), Vec::new());
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        // `--show-versions` prints `id@1.2.3`.
        let id = line.split('@').next().unwrap_or(line);
        if valid_extension_id(id) {
            if !ids.iter().any(|x: &String| x.eq_ignore_ascii_case(id)) {
                ids.push(id.to_string());
            }
        } else {
            rejected.push(line.to_string());
        }
    }
    (ids, rejected)
}

/// `~/.vscode/extensions/extensions.json` (an array of `{ "identifier": { "id": "..." } }`).
pub fn parse_extensions_json(text: &str) -> Result<Vec<String>, String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("extensions.json is unreadable: {e}"))?;
    let items = value.as_array().ok_or("extensions.json is not a list")?;
    let mut ids: Vec<String> = Vec::new();
    for item in items {
        if let Some(id) = item.pointer("/identifier/id").and_then(Value::as_str).filter(|id| valid_extension_id(id)) {
            if !ids.iter().any(|x| x.eq_ignore_ascii_case(id)) {
                ids.push(id.to_string());
            }
        }
    }
    Ok(ids)
}

/// Arguments for `code` (or `codium`) to install `id`; `Err` for an id that is not valid.
pub fn install_args(id: &str) -> Result<Vec<String>, String> {
    if !valid_extension_id(id) {
        return Err(format!("{id:?} is not a valid extension id"));
    }
    Ok(vec!["--install-extension".into(), id.to_string(), "--force".into()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_ids_are_validated() {
        for ok in ["ms-python.python", "rust-lang.rust-analyzer", "GitHub.copilot", "esbenp.prettier-vscode", "a.b"] {
            assert!(valid_extension_id(ok), "{ok}");
        }
        for bad in ["", "nodot", ".x", "x.", "a b.c", "a.b;rm", "--install-extension.x", "a.b c", "pub.na$me", "a.b\nc", "$(id).x", "a.-b", "x.y@1"] {
            assert!(!valid_extension_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn list_output_is_parsed_deduplicated_and_cleaned() {
        let text = "ms-python.python\r\nrust-lang.rust-analyzer@0.3.2\n\n  MS-Python.Python \nnot an id\n$(reboot).x\n";
        let (ids, rejected) = parse_list_output(text);
        assert_eq!(ids, ["ms-python.python", "rust-lang.rust-analyzer"]);
        assert_eq!(rejected, ["not an id", "$(reboot).x"]);
    }

    #[test]
    fn extensions_json_yields_ids_and_ignores_junk() {
        let json = r#"[{"identifier":{"id":"ms-python.python","uuid":"x"},"version":"1"},
                       {"identifier":{"id":"bad id"}},{"nope":1},{"identifier":{"id":"MS-Python.python"}},
                       {"identifier":{"id":"redhat.vscode-yaml"}}]"#;
        assert_eq!(parse_extensions_json(json).unwrap(), ["ms-python.python", "redhat.vscode-yaml"]);
        assert!(parse_extensions_json("{}").is_err());
        assert!(parse_extensions_json("garbage").is_err());
    }

    #[test]
    fn install_commands_are_argument_lists_for_valid_ids_only() {
        assert_eq!(install_args("ms-python.python").unwrap(), ["--install-extension", "ms-python.python", "--force"]);
        assert!(install_args("x; rm -rf /").is_err());
        assert!(install_args("--uninstall-extension").is_err());
    }
}
