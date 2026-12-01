//! Account folders and the environment Tamma was launched from.
//!
//! "Normal sign-in" always means a tool's default folder (`~/.claude`, `~/.codex`, ...). The
//! account a GUI app uses must not depend on how it happened to be launched, so tool
//! account-folder variables such as `CLAUDE_CONFIG_DIR` are never passed on to the background
//! service or to tool processes. When one was set, Settings tells the user once and offers to
//! add that folder as its own account.
use std::path::{Path, PathBuf};
use tamma_core::tool_folders::{default_folder, is_tool_folder_var, TOOL_FOLDER_VARS};

/// The launch environment without any tool account-folder variable.
pub fn launch_env() -> Vec<(String, String)> {
    tamma_core::tool_folders::without_tool_folder_vars(std::env::vars())
}

/// Removes every tool account-folder variable from a child command's environment.
pub fn scrub(cmd: &mut std::process::Command) {
    for (var, _) in TOOL_FOLDER_VARS {
        cmd.env_remove(var);
    }
}

fn home_dir(env: &[(String, String)]) -> Option<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env.iter()
        .rev()
        .find(|(k, v)| k.eq_ignore_ascii_case(key) && !v.is_empty())
        .map(|(_, v)| PathBuf::from(v))
}

/// Shows the home folder as `~`.
pub fn tilde(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rel) if rel.as_os_str().is_empty() => "~".to_owned(),
        Some(rel) => format!("~/{}", rel.to_string_lossy().replace('\\', "/")),
        None => path.to_string_lossy().into_owned(),
    }
}

/// A tool account-folder variable Tamma was launched with that differs from the tool's default.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct InheritedFolder {
    pub variable: String,
    /// The inherited folder, with the home folder shown as `~`.
    pub folder: String,
    /// The tool's default folder, with the home folder shown as `~`, when it has one.
    pub default_folder: Option<String>,
}

/// Lists inherited tool folders that point somewhere other than the tool's default.
pub fn inherited_folders(env: &[(String, String)]) -> Vec<InheritedFolder> {
    let home = home_dir(env);
    let mut found = Vec::new();
    for (key, value) in env {
        let value = value.trim();
        if value.is_empty() || !is_tool_folder_var(key) {
            continue;
        }
        let Some((variable, _)) = TOOL_FOLDER_VARS
            .iter()
            .find(|(v, _)| v.eq_ignore_ascii_case(key))
        else {
            continue;
        };
        if found
            .iter()
            .any(|f: &InheritedFolder| f.variable == *variable)
        {
            continue;
        }
        let raw = PathBuf::from(value);
        let path = match (raw.strip_prefix("~"), &home) {
            (Ok(rel), Some(home)) => home.join(rel),
            _ => raw,
        };
        let default = default_folder(variable).and_then(|rel| Some(home.as_ref()?.join(rel)));
        let normalize = |p: &Path| p.components().collect::<PathBuf>();
        if default
            .as_deref()
            .is_some_and(|d| normalize(d) == normalize(&path))
        {
            continue;
        }
        found.push(InheritedFolder {
            variable: (*variable).to_owned(),
            folder: tilde(&path, home.as_deref()),
            default_folder: default.map(|d| tilde(&d, home.as_deref())),
        });
    }
    found
}

/// Tool account-folder variables Tamma was launched with, which it now ignores.
#[tauri::command]
pub fn inherited_account_folders() -> Vec<InheritedFolder> {
    inherited_folders(&std::env::vars().collect::<Vec<_>>())
}

/// How the account-folder picker opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerOptions {
    /// Folder the picker starts in (the home folder).
    pub start: Option<PathBuf>,
    /// Whether hidden (dot) folders are listed. Account folders such as `~/.claude-work` are
    /// hidden, so the native macOS panel shows them; other platforms' pickers cannot be told
    /// to, and the form explains how to type or paste a path instead.
    pub shows_hidden: bool,
}

pub fn picker_options(env: &[(String, String)]) -> PickerOptions {
    PickerOptions {
        start: home_dir(env),
        shows_hidden: cfg!(target_os = "macos"),
    }
}

#[cfg(target_os = "macos")]
pub fn pick_folder_macos(options: &PickerOptions) -> Option<PathBuf> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSOpenPanel;
    use objc2_foundation::{NSString, NSURL};
    // `NSModalResponseOK`.
    const OK: isize = 1;
    let mtm = MainThreadMarker::new()?;
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(false);
    panel.setCanChooseDirectories(true);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(true);
    panel.setShowsHiddenFiles(options.shows_hidden);
    if let Some(start) = &options.start {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&start.to_string_lossy()));
        panel.setDirectoryURL(Some(&url));
    }
    if panel.runModal() != OK {
        return None;
    }
    let path = panel.URL()?.path()?;
    Some(PathBuf::from(path.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn spawned_processes_never_inherit_tool_folders() {
        let mut cmd = std::process::Command::new("true");
        cmd.env("CLAUDE_CONFIG_DIR", "/elsewhere");
        scrub(&mut cmd);
        let envs: Vec<_> = cmd.get_envs().collect();
        for (var, _) in TOOL_FOLDER_VARS {
            assert!(
                envs.iter()
                    .any(|(k, v)| k.to_str() == Some(*var) && v.is_none()),
                "{var} must be removed"
            );
        }
    }

    #[test]
    fn reports_only_folders_that_differ_from_the_default() {
        let home = if cfg!(windows) {
            "C:\\Users\\someone"
        } else {
            "/home/someone"
        };
        let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let other = PathBuf::from(home).join(".claude_other");
        let codex_default = PathBuf::from(home).join(".codex");
        let found = inherited_folders(&env(&[
            (home_key, home),
            ("CLAUDE_CONFIG_DIR", &other.to_string_lossy()),
            ("CODEX_HOME", &codex_default.to_string_lossy()),
            ("GEMINI_HOME", ""),
            ("PATH", "/usr/bin"),
        ]));
        assert_eq!(
            found,
            [InheritedFolder {
                variable: "CLAUDE_CONFIG_DIR".into(),
                folder: "~/.claude_other".into(),
                default_folder: Some("~/.claude".into()),
            }]
        );
        assert!(launch_env().iter().all(|(k, _)| !is_tool_folder_var(k)));
    }

    #[test]
    fn picker_starts_at_home_and_shows_hidden_folders_on_macos() {
        let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let options = picker_options(&env(&[(home_key, "/home/someone")]));
        assert_eq!(options.start, Some(PathBuf::from("/home/someone")));
        assert_eq!(options.shows_hidden, cfg!(target_os = "macos"));
    }
}
