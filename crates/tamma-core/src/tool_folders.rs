//! Account-folder variables of the coding tools Tamma launches.
//!
//! "Normal sign-in" always means a tool's own default folder. A GUI app must not change which
//! account it uses depending on the shell it happened to be launched from, so these variables
//! are never inherited from the launch environment; each account sets its folder explicitly.

/// Each tool-specific folder variable with its default folder relative to the home folder
/// (`None` when the tool has no single default folder). Generic XDG variables are not listed:
/// they belong to the whole desktop session, not to one tool.
pub const TOOL_FOLDER_VARS: &[(&str, Option<&str>)] = &[
    ("CLAUDE_CONFIG_DIR", Some(".claude")),
    ("CODEX_HOME", Some(".codex")),
    ("CURSOR_CONFIG_DIR", Some(".cursor")),
    ("PI_CODING_AGENT_DIR", Some(".pi/agent")),
    ("GEMINI_HOME", Some(".gemini")),
    ("KIMI_CODE_HOME", Some(".kimi-code")),
    ("KIMI_SHARE_DIR", Some(".kimi")),
    ("QWEN_HOME", Some(".qwen")),
    ("GOOSE_PATH_ROOT", None),
];

/// Whether `key` is a tool account-folder variable (case-insensitive, as on Windows).
pub fn is_tool_folder_var(key: &str) -> bool {
    TOOL_FOLDER_VARS
        .iter()
        .any(|(var, _)| var.eq_ignore_ascii_case(key))
}

/// The tool's default folder relative to the home folder, e.g. `.claude`.
pub fn default_folder(var: &str) -> Option<&'static str> {
    TOOL_FOLDER_VARS
        .iter()
        .find(|(v, _)| v.eq_ignore_ascii_case(var))
        .and_then(|(_, rel)| *rel)
}

/// Drops every tool account-folder variable from an inherited environment.
pub fn without_tool_folder_vars<I>(vars: I) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (String, String)>,
{
    vars.into_iter()
        .filter(|(k, _)| !is_tool_folder_var(k))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_every_tool_folder_var_and_keeps_the_rest() {
        let env = [
            ("CLAUDE_CONFIG_DIR", "/elsewhere/claude"),
            ("codex_home", "/elsewhere/codex"),
            ("GEMINI_HOME", "/elsewhere/gemini"),
            ("XDG_CONFIG_HOME", "/xdg"),
            ("HOME", "/home/someone"),
            ("PATH", "/usr/bin"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let kept = without_tool_folder_vars(env);
        let keys: Vec<_> = kept.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["XDG_CONFIG_HOME", "HOME", "PATH"]);
        assert_eq!(default_folder("CLAUDE_CONFIG_DIR"), Some(".claude"));
        assert_eq!(default_folder("CODEX_HOME"), Some(".codex"));
        assert_eq!(default_folder("GOOSE_PATH_ROOT"), None);
    }
}
