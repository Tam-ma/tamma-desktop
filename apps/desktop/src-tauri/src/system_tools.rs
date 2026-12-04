//! Read-only host detection for the non-provider command-line tools Tamma needs
//! (`git`, `node`, `npm`, `gh`, and project check tools).
//!
//! Never spawns an installer or runs any tool binary: checks only the trusted `PATH`
//! and standard install folders that `tool_path` allows (never project folders,
//! worktrees, `~/.tamma`, world-writable, or relative folders).

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::ipc::CommandError;

/// Core non-provider tools checked by default in Settings.
pub const CORE_SYSTEM_TOOLS: &[&str] = &["git", "node", "npm", "gh"];

/// Closed set of non-provider tools this command may inspect.
pub const KNOWN_SYSTEM_TOOLS: &[&str] = &[
    "git", "node", "npm", "gh", "pnpm", "yarn", "bun", "cargo", "python", "uv", "chromium",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemToolDetection {
    pub id: String,
    pub binary_name: String,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    /// Where Tamma looked when the tool wasn't found.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub searched: Vec<String>,
    pub checked_at_ms: i64,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn canonical_tool_id(raw: &str) -> Result<&'static str, CommandError> {
    let key = raw.trim().to_ascii_lowercase();
    match key.as_str() {
        "git" => Ok("git"),
        "node" | "nodejs" => Ok("node"),
        "npm" | "npx" => Ok("npm"),
        "gh" => Ok("gh"),
        "pnpm" => Ok("pnpm"),
        "yarn" => Ok("yarn"),
        "bun" => Ok("bun"),
        "cargo" | "rustc" => Ok("cargo"),
        "python" | "python3" | "py" => Ok("python"),
        "uv" | "uvx" => Ok("uv"),
        "chromium" | "chrome" => Ok("chromium"),
        _ => Err(CommandError::new(
            "SYSTEM_TOOL.UNKNOWN",
            "Unknown tool requested",
        )),
    }
}

fn default_binary_name(id: &str, is_windows: bool) -> &'static str {
    match id {
        "git" => "git",
        "node" => "node",
        "npm" => "npm",
        "gh" => "gh",
        "pnpm" => "pnpm",
        "yarn" => "yarn",
        "bun" => "bun",
        "cargo" => "cargo",
        "python" => {
            if is_windows {
                "python"
            } else {
                "python3"
            }
        }
        "uv" => "uv",
        "chromium" => "chromium",
        _ => "",
    }
}

fn excluded_roots(env: &[(String, String)]) -> Vec<PathBuf> {
    let mut roots = tamma_core::tool_path::excluded_roots();
    for key in ["HOME", "USERPROFILE"] {
        if let Some((_, val)) = env.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
            if !val.trim().is_empty() {
                roots.push(PathBuf::from(val).join(".tamma"));
            }
        }
    }
    roots
}

fn allowed_path(path: PathBuf, excluded: &[PathBuf]) -> Option<PathBuf> {
    if !tamma_core::tool_path::is_local_absolute(&path)
        || !tamma_core::tool_path::usable_program(&path)
        || !path
            .parent()
            .is_some_and(|d| tamma_core::tool_path::usable_entry(d, excluded))
    {
        return None;
    }
    Some(path)
}

fn resolve_windows_program_files(
    env: &[(String, String)],
    rel: &[&str],
    excluded: &[PathBuf],
) -> Option<PathBuf> {
    for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        let Some(base) = env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(var))
            .and_then(|(_, v)| tamma_core::tool_path::local_folder(v))
        else {
            continue;
        };
        let mut candidate = base;
        for part in rel {
            candidate.push(part);
        }
        if candidate.is_file()
            && candidate
                .parent()
                .is_some_and(|d| tamma_core::tool_path::usable_entry(d, excluded))
            && tamma_core::tool_path::usable_program(&candidate)
        {
            return Some(candidate);
        }
    }
    None
}

fn resolve_chromium_in_env(
    env: &[(String, String)],
    excluded: &[PathBuf],
    is_windows: bool,
    is_macos: bool,
) -> Option<PathBuf> {
    if is_macos {
        for candidate in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if is_windows {
        for rel in [
            &["Google", "Chrome", "Application", "chrome.exe"][..],
            &["Chromium", "Application", "chrome.exe"][..],
            &["Microsoft", "Edge", "Application", "msedge.exe"][..],
            &["BraveSoftware", "Brave-Browser", "Application", "brave.exe"][..],
        ] {
            if let Some(p) = resolve_windows_program_files(env, rel, excluded) {
                return Some(p);
            }
        }
    }
    let names: &[&str] = if is_windows {
        &["chrome", "chromium", "msedge"]
    } else {
        &[
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
        ]
    };
    names
        .iter()
        .find_map(|name| crate::providers::resolve_executable_in_env(name, env, is_windows))
}

/// Resolves one known non-provider tool in `env` without running any process.
pub fn resolve_system_tool_in_env(
    id: &str,
    env: &[(String, String)],
    excluded: &[PathBuf],
    is_windows: bool,
    is_macos: bool,
) -> Option<PathBuf> {
    let found = match id {
        "git" => {
            // Mirror `project_create::resolve_git`, parameterized by `is_windows` for tests.
            let mut git = crate::providers::resolve_executable_in_env("git", env, is_windows);
            if git.is_none() && is_windows {
                git = resolve_windows_program_files(env, &["Git", "cmd", "git.exe"], excluded);
            }
            git.filter(|p| !crate::providers::is_windows_batch_shim(p))
        }
        "gh" => crate::connectors::resolve_gh_binary_in_env(env, is_windows),
        "node" => {
            crate::providers::resolve_executable_in_env("node", env, is_windows).or_else(|| {
                is_windows
                    .then(|| resolve_windows_program_files(env, &["nodejs", "node.exe"], excluded))
                    .flatten()
            })
        }
        "npm" => {
            crate::providers::resolve_executable_in_env("npm", env, is_windows).or_else(|| {
                is_windows
                    .then(|| resolve_windows_program_files(env, &["nodejs", "npm.cmd"], excluded))
                    .flatten()
            })
        }
        "python" => {
            let names: &[&str] = if is_windows {
                &["python", "python3"]
            } else {
                &["python3", "python"]
            };
            names
                .iter()
                .find_map(|n| crate::providers::resolve_executable_in_env(n, env, is_windows))
        }
        "chromium" => resolve_chromium_in_env(env, excluded, is_windows, is_macos),
        other => crate::providers::resolve_executable_in_env(other, env, is_windows),
    };
    found.and_then(|p| allowed_path(p, excluded))
}

/// Inspects the given known tools in `env` (pure filesystem check; never executes them).
pub fn detect_system_tools_in_env(
    ids: &[&str],
    env: &[(String, String)],
    excluded: &[PathBuf],
    is_windows: bool,
    is_macos: bool,
) -> Vec<SystemToolDetection> {
    let checked = now_ms();
    let searched_dirs: Vec<String> = crate::providers::search_dirs(env, is_windows)
        .into_iter()
        .filter(|d| !tamma_core::tool_path::inside_any(d, excluded))
        .map(|d| d.display().to_string())
        .collect();

    ids.iter()
        .map(|id| {
            let binary_name = default_binary_name(id, is_windows).to_owned();
            match resolve_system_tool_in_env(id, env, excluded, is_windows, is_macos) {
                Some(path) => SystemToolDetection {
                    id: (*id).to_owned(),
                    binary_name,
                    installed: true,
                    binary_path: Some(path.display().to_string()),
                    searched: Vec::new(),
                    checked_at_ms: checked,
                },
                None => SystemToolDetection {
                    id: (*id).to_owned(),
                    binary_name,
                    installed: false,
                    binary_path: None,
                    searched: searched_dirs.clone(),
                    checked_at_ms: checked,
                },
            }
        })
        .collect()
}

fn live_env() -> Vec<(String, String)> {
    let mut env = crate::account_env::launch_env();
    tamma_core::tool_path::apply_to_vars(&mut env);
    env
}

/// Checks whether Tamma's non-provider tools (`git`, `node`, `npm`, `gh`, …) are available
/// on this computer. Read-only: never spawns a tool or runs an installer.
#[tauri::command]
pub async fn detect_system_tools(
    tools: Option<Vec<String>>,
) -> Result<Vec<SystemToolDetection>, CommandError> {
    let ids: Vec<&'static str> = match tools {
        Some(list) if !list.is_empty() => {
            let mut out = Vec::with_capacity(list.len());
            for item in &list {
                let id = canonical_tool_id(item)?;
                if !out.contains(&id) {
                    out.push(id);
                }
            }
            out
        }
        _ => CORE_SYSTEM_TOOLS.to_vec(),
    };

    tokio::task::spawn_blocking(move || {
        let env = live_env();
        let excluded = excluded_roots(&env);
        detect_system_tools_in_env(
            &ids,
            &env,
            &excluded,
            cfg!(windows),
            cfg!(target_os = "macos"),
        )
    })
    .await
    .map_err(|_| CommandError::new("SYSTEM_TOOL.DETECT_FAILED", "Could not check tools"))
}

/// Returns whether a path looks like an excluded tool root (for tests).
#[cfg(test)]
fn is_excluded(p: &std::path::Path, excluded: &[PathBuf]) -> bool {
    tamma_core::tool_path::inside_any(p, excluded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_tools() {
        let err = canonical_tool_id("rm").unwrap_err();
        assert_eq!(err.code, "SYSTEM_TOOL.UNKNOWN");
        assert!(canonical_tool_id("../git").is_err());
        assert_eq!(canonical_tool_id("Git").unwrap(), "git");
        assert_eq!(canonical_tool_id("nodejs").unwrap(), "node");
        assert_eq!(canonical_tool_id("npx").unwrap(), "npm");
        assert_eq!(canonical_tool_id("python3").unwrap(), "python");
    }

    #[cfg(unix)]
    #[test]
    fn finds_installed_tools_and_reports_searched_dirs_when_missing() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        for name in ["git", "node"] {
            let p = bin.join(name);
            std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let env = vec![
            ("PATH".into(), bin.display().to_string()),
            ("HOME".into(), dir.path().display().to_string()),
        ];
        // Exclude system paths so host-installed tools do not interfere with the missing check.
        let excluded = vec![
            PathBuf::from("/usr"),
            PathBuf::from("/bin"),
            PathBuf::from("/opt"),
            PathBuf::from("/sbin"),
            PathBuf::from("/nix"),
            dir.path().join(".tamma"),
        ];
        let results = detect_system_tools_in_env(
            &["git", "node", "npm", "gh"],
            &env,
            &excluded,
            false,
            false,
        );
        assert_eq!(results.len(), 4);

        assert!(results[0].installed);
        assert_eq!(results[0].id, "git");
        assert_eq!(
            results[0].binary_path,
            Some(bin.join("git").display().to_string())
        );
        assert!(results[0].searched.is_empty());

        assert!(results[1].installed);
        assert_eq!(results[1].id, "node");

        assert!(!results[2].installed);
        assert_eq!(results[2].id, "npm");
        assert_eq!(results[2].binary_path, None);
        assert!(results[2].searched.contains(&bin.display().to_string()));

        assert!(!results[3].installed);
        assert_eq!(results[3].id, "gh");
        assert_eq!(results[3].binary_path, None);
        assert!(results[3].searched.contains(&bin.display().to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_tools_inside_excluded_or_tamma_folders() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let tamma_bin = dir.path().join(".tamma").join("bin");
        std::fs::create_dir_all(&tamma_bin).unwrap();
        let planted = tamma_bin.join("node");
        std::fs::write(&planted, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755)).unwrap();

        let env = vec![
            ("PATH".into(), tamma_bin.display().to_string()),
            ("HOME".into(), dir.path().display().to_string()),
        ];
        let excluded = vec![
            PathBuf::from("/usr"),
            PathBuf::from("/bin"),
            PathBuf::from("/opt"),
            PathBuf::from("/sbin"),
            PathBuf::from("/nix"),
            dir.path().join(".tamma"),
        ];
        assert!(is_excluded(&planted, &excluded));
        assert_eq!(
            resolve_system_tool_in_env("node", &env, &excluded, false, false),
            None
        );
    }

    #[test]
    fn resolves_windows_node_and_git_from_program_files() {
        let dir =
            tempfile::tempdir_in(tamma_core::tool_path::neutral_temp_root().unwrap()).unwrap();
        let node_dir = dir.path().join("nodejs");
        let git_dir = dir.path().join("Git").join("cmd");
        std::fs::create_dir_all(&node_dir).unwrap();
        std::fs::create_dir_all(&git_dir).unwrap();
        let node_exe = node_dir.join("node.exe");
        let npm_cmd = node_dir.join("npm.cmd");
        let git_exe = git_dir.join("git.exe");
        std::fs::write(&node_exe, b"MZ").unwrap();
        std::fs::write(&npm_cmd, b"@echo off\r\n").unwrap();
        std::fs::write(&git_exe, b"MZ").unwrap();

        let env = vec![
            ("PATH".into(), String::new()),
            ("ProgramFiles".into(), dir.path().display().to_string()),
        ];
        assert_eq!(
            resolve_system_tool_in_env("node", &env, &[], true, false),
            Some(node_exe.clone())
        );
        assert_eq!(
            resolve_system_tool_in_env("npm", &env, &[], true, false),
            Some(npm_cmd)
        );
        assert_eq!(
            resolve_system_tool_in_env("git", &env, &[], true, false),
            Some(git_exe)
        );

        let excluded = vec![dir.path().to_path_buf()];
        assert!(is_excluded(&node_exe, &excluded));
        assert_eq!(
            resolve_system_tool_in_env("node", &env, &excluded, true, false),
            None
        );
    }
}
