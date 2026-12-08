//! Account folders and the environment Tamma was launched from.
//!
//! "Normal sign-in" always means a tool's default folder (`~/.claude`, `~/.codex`, ...). The
//! account a GUI app uses must not depend on how it happened to be launched, so tool
//! account-folder variables such as `CLAUDE_CONFIG_DIR` are never passed on to the background
//! service or to tool processes. When one was set, Settings tells the user once and offers to
//! add that folder as its own account.
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use tamma_core::process::Cmd;
use tamma_core::tool_folders::{default_folder, is_tool_folder_var, TOOL_FOLDER_VARS};

/// The launch environment without any tool account-folder variable. Values that are not valid
/// Unicode are skipped rather than aborting.
pub fn launch_env() -> Vec<(String, String)> {
    tamma_core::tool_folders::without_tool_folder_vars(
        std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
    )
}

/// Removes every tool account-folder variable from a child command's environment.
pub fn scrub(cmd: &mut Cmd) {
    for (var, _) in TOOL_FOLDER_VARS {
        cmd.env_remove(var);
    }
}

fn home_dir(env: &[(OsString, OsString)]) -> Option<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env.iter()
        .rev()
        .find(|(k, v)| k.to_str().is_some_and(|k| k.eq_ignore_ascii_case(key)) && !v.is_empty())
        .map(|(_, v)| PathBuf::from(v))
}

/// Lexically resolves `.` and `..`, and folds case where the file system usually ignores it.
fn comparable(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    if cfg!(any(windows, target_os = "macos")) {
        PathBuf::from(out.to_string_lossy().to_lowercase())
    } else {
        out
    }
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
pub fn inherited_folders(env: &[(OsString, OsString)]) -> Vec<InheritedFolder> {
    let home = home_dir(env);
    let mut found = Vec::new();
    for (key, value) in env {
        let Some(key) = key.to_str() else { continue };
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
        if default
            .as_deref()
            .is_some_and(|d| comparable(d) == comparable(&path))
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

/// Tool account-folder variables set in `env`, as `(variable, value)`, unchanged: the folder a
/// person signed in with must reach a tool spelled exactly the same.
pub fn inherited_tool_folders(env: &[(OsString, OsString)]) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = Vec::new();
    for (key, value) in env {
        let (Some(key), Some(value)) = (key.to_str(), value.to_str()) else {
            continue;
        };
        let Some((variable, _)) = TOOL_FOLDER_VARS
            .iter()
            .find(|(v, _)| v.eq_ignore_ascii_case(key))
        else {
            continue;
        };
        if !value.is_empty() && !found.iter().any(|(v, _)| v == variable) {
            found.push(((*variable).to_owned(), value.to_owned()));
        }
    }
    found
}

/// Tool account-folder variables Tamma was launched with, which it now ignores.
#[tauri::command]
pub fn inherited_account_folders() -> Vec<InheritedFolder> {
    inherited_folders(&std::env::vars_os().collect::<Vec<_>>())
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

pub fn picker_options(env: &[(OsString, OsString)]) -> PickerOptions {
    PickerOptions {
        start: home_dir(env),
        shows_hidden: cfg!(target_os = "macos"),
    }
}

#[cfg(target_os = "macos")]
pub fn pick_folder_macos(options: &PickerOptions) -> Option<PathBuf> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::NSURL;
    let mtm = MainThreadMarker::new()?;
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(false);
    panel.setCanChooseDirectories(true);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(true);
    panel.setShowsHiddenFiles(options.shows_hidden);
    if let Some(start) = &options.start {
        if let Some(url) = NSURL::from_directory_path(start) {
            panel.setDirectoryURL(Some(&url));
        }
    }
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    panel.URL()?.to_file_path()
}

/// The native file panel, showing hidden folders (`~/.local/bin`), for choosing a program.
#[cfg(target_os = "macos")]
pub fn pick_file_macos(options: &PickerOptions) -> Option<PathBuf> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::NSURL;
    let mtm = MainThreadMarker::new()?;
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(false);
    // A program is usually a link (`~/.local/bin/claude`): keep the link, not where it points,
    // so an update that moves its target still works.
    panel.setResolvesAliases(false);
    panel.setShowsHiddenFiles(options.shows_hidden);
    if let Some(start) = &options.start {
        if let Some(url) = NSURL::from_directory_path(start) {
            panel.setDirectoryURL(Some(&url));
        }
    }
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    panel.URL()?.to_file_path()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    #[test]
    fn spawned_processes_never_inherit_tool_folders() {
        let mut cmd = tamma_core::process::Cmd::new("true");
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
    fn the_default_folder_matches_regardless_of_dots_and_case_where_the_system_ignores_case() {
        let home = if cfg!(windows) {
            "C:\\Users\\someone"
        } else {
            "/home/someone"
        };
        let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let dotted = PathBuf::from(home).join("x").join("..").join(".codex");
        assert!(inherited_folders(&env(&[
            (home_key, home),
            ("CODEX_HOME", &dotted.to_string_lossy())
        ]))
        .is_empty());
        let upper = PathBuf::from(home).join(".CLAUDE");
        let found = inherited_folders(&env(&[
            (home_key, home),
            ("CLAUDE_CONFIG_DIR", &upper.to_string_lossy()),
        ]));
        assert_eq!(found.is_empty(), cfg!(any(windows, target_os = "macos")));
    }

    #[test]
    fn inherited_tool_folders_are_passed_unchanged() {
        let found = inherited_tool_folders(&env(&[
            ("PATH", "/usr/bin"),
            ("CLAUDE_CONFIG_DIR", "/home/Dev/.claude-MSD"),
            ("CODEX_HOME", ""),
        ]));
        assert_eq!(
            found,
            vec![(
                "CLAUDE_CONFIG_DIR".to_owned(),
                "/home/Dev/.claude-MSD".to_owned()
            )]
        );
    }

    #[cfg(unix)]
    #[test]
    fn values_that_are_not_unicode_do_not_abort() {
        use std::os::unix::ffi::OsStringExt;
        let bad = OsString::from_vec(vec![b'/', 0xff, b'x']);
        let found = inherited_folders(&[
            (OsString::from("HOME"), OsString::from("/home/someone")),
            (OsString::from("CLAUDE_CONFIG_DIR"), bad),
        ]);
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn picker_starts_at_home_and_shows_hidden_folders_on_macos() {
        let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let options = picker_options(&env(&[(home_key, "/home/someone")]));
        assert_eq!(options.start, Some(PathBuf::from("/home/someone")));
        assert_eq!(options.shows_hidden, cfg!(target_os = "macos"));
    }
}

#[cfg(test)]
#[test]
fn duplicate_launch_variables_keep_the_first_nonempty_value() {
    let vars = [
        ("CLAUDE_CONFIG_DIR", ""),
        ("claude_config_dir", "first"),
        ("CLAUDE_CONFIG_DIR", "second"),
        ("CODEX_HOME", "other"),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v.into()))
    .collect::<Vec<_>>();
    assert_eq!(
        inherited_tool_folders(&vars),
        [
            ("CLAUDE_CONFIG_DIR".into(), "first".into()),
            ("CODEX_HOME".into(), "other".into())
        ]
    );
}
