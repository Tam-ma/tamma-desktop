//! Read-only host detection for the non-provider command-line tools Tamma needs
//! (`git`, `node`, `npm`, `gh`, and project check tools).
//!
//! Never spawns an installer or runs any tool binary: checks only the trusted `PATH`
//! and standard install folders that `tool_path` allows (never project folders,
//! worktrees, `~/.tamma`, world-writable, or relative folders).

use std::path::{Path, PathBuf};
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

/// Returns whether `p` is inside any caller-excluded tool root.
fn is_excluded(p: &Path, excluded: &[PathBuf]) -> bool {
    tamma_core::tool_path::inside_any(p, excluded)
}

fn is_executable_file(path: &Path, is_windows: bool, pathext: &[String]) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if is_windows {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        let dotted = format!(".{}", ext.to_ascii_lowercase());
        return pathext.iter().any(|p| p == &dotted);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn allowed_path(path: PathBuf, excluded: &[PathBuf]) -> Option<PathBuf> {
    if !tamma_core::tool_path::is_local_absolute(&path)
        || is_excluded(&path, excluded)
        || !tamma_core::tool_path::usable_program(&path)
        || !path
            .parent()
            .is_some_and(|d| tamma_core::tool_path::usable_entry(d, excluded))
    {
        return None;
    }
    let real = std::fs::canonicalize(&path).ok()?;
    if !tamma_core::tool_path::is_local_absolute(&real) || is_excluded(&real, excluded) {
        return None;
    }
    Some(path)
}

/// Searches usable `PATH` and standard install folders for `program`, enforcing `excluded`
/// on every candidate and its canonical target so rejected entries never shadow valid ones
/// later on `PATH`.
fn resolve_bare_in_env(
    program: &str,
    env: &[(String, String)],
    excluded: &[PathBuf],
    is_windows: bool,
    reject_batch_shim: bool,
) -> Option<PathBuf> {
    let pathext = if is_windows {
        crate::providers::windows_pathext(env)
    } else {
        Vec::new()
    };
    let candidates = crate::providers::candidate_filenames(program, &pathext, is_windows);
    for dir in crate::providers::search_dirs(env, is_windows) {
        if !tamma_core::tool_path::usable_entry(&dir, excluded) {
            continue;
        }
        for name in &candidates {
            let candidate = dir.join(name);
            if reject_batch_shim && crate::providers::is_windows_batch_shim(&candidate) {
                continue;
            }
            if is_executable_file(&candidate, is_windows, &pathext) {
                if let Some(allowed) = allowed_path(candidate, excluded) {
                    return Some(allowed);
                }
            }
        }
    }
    None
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
        if candidate.is_file() {
            if let Some(allowed) = allowed_path(candidate, excluded) {
                return Some(allowed);
            }
        }
    }
    None
}

fn chromium_in_applications(applications: &Path, excluded: &[PathBuf]) -> Option<PathBuf> {
    for candidate in [
        "Google Chrome.app/Contents/MacOS/Google Chrome",
        "Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
        "Chromium.app/Contents/MacOS/Chromium",
        "Brave Browser.app/Contents/MacOS/Brave Browser",
        "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    ] {
        let p = applications.join(candidate);
        if p.is_file() {
            if let Some(allowed) = allowed_path(p, excluded) {
                return Some(allowed);
            }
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
        if let Some(p) = chromium_in_applications(Path::new("/Applications"), excluded) {
            return Some(p);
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
        .find_map(|name| resolve_bare_in_env(name, env, excluded, is_windows, false))
}

/// Resolves one known non-provider tool in `env` without running any process.
pub fn resolve_system_tool_in_env(
    id: &str,
    env: &[(String, String)],
    excluded: &[PathBuf],
    is_windows: bool,
    is_macos: bool,
) -> Option<PathBuf> {
    match id {
        "git" => resolve_bare_in_env("git", env, excluded, is_windows, true).or_else(|| {
            is_windows
                .then(|| resolve_windows_program_files(env, &["Git", "cmd", "git.exe"], excluded))
                .flatten()
                .filter(|p| !crate::providers::is_windows_batch_shim(p))
        }),
        "gh" => resolve_bare_in_env("gh", env, excluded, is_windows, false).or_else(|| {
            is_windows
                .then(|| resolve_windows_program_files(env, &["GitHub CLI", "gh.exe"], excluded))
                .flatten()
        }),
        "node" => resolve_bare_in_env("node", env, excluded, is_windows, false).or_else(|| {
            is_windows
                .then(|| resolve_windows_program_files(env, &["nodejs", "node.exe"], excluded))
                .flatten()
        }),
        "npm" => resolve_bare_in_env("npm", env, excluded, is_windows, false).or_else(|| {
            is_windows
                .then(|| resolve_windows_program_files(env, &["nodejs", "npm.cmd"], excluded))
                .flatten()
        }),
        "python" => {
            let names: &[&str] = if is_windows {
                &["python", "python3"]
            } else {
                &["python3", "python"]
            };
            names
                .iter()
                .find_map(|n| resolve_bare_in_env(n, env, excluded, is_windows, false))
        }
        "chromium" => resolve_chromium_in_env(env, excluded, is_windows, is_macos),
        other => resolve_bare_in_env(other, env, excluded, is_windows, false),
    }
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

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_into_excluded_root_and_continues_searching() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let dir =
            tempfile::tempdir_in(tamma_core::tool_path::neutral_temp_root().unwrap()).unwrap();
        let excluded_dir = dir.path().join("excluded");
        let first_bin = dir.path().join("first-bin");
        let second_bin = dir.path().join("second-bin");
        for d in [&excluded_dir, &first_bin, &second_bin] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let target = excluded_dir.join("node");
        std::fs::write(&target, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();

        let link = first_bin.join("node");
        symlink(&target, &link).unwrap();

        let valid = second_bin.join("node");
        std::fs::write(&valid, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&valid, std::fs::Permissions::from_mode(0o755)).unwrap();

        let excluded = vec![
            PathBuf::from("/usr"),
            PathBuf::from("/bin"),
            PathBuf::from("/opt"),
            PathBuf::from("/sbin"),
            PathBuf::from("/nix"),
            dir.path().join(".tamma"),
            excluded_dir.clone(),
        ];

        // Symlink alone in a trusted dir pointing into an excluded root is rejected.
        let env_link_only = vec![
            ("PATH".into(), first_bin.display().to_string()),
            ("HOME".into(), dir.path().display().to_string()),
        ];
        assert_eq!(
            resolve_system_tool_in_env("node", &env_link_only, &excluded, false, false),
            None
        );

        // With a valid candidate later on PATH, resolution skips the symlink and finds it.
        let env_both = vec![
            (
                "PATH".into(),
                format!("{}:{}", first_bin.display(), second_bin.display()),
            ),
            ("HOME".into(), dir.path().display().to_string()),
        ];
        assert_eq!(
            resolve_system_tool_in_env("node", &env_both, &excluded, false, false),
            Some(valid)
        );
    }

    #[cfg(unix)]
    #[test]
    fn excluded_dir_earlier_on_path_does_not_shadow_later_valid_candidate() {
        use std::os::unix::fs::PermissionsExt;

        let dir =
            tempfile::tempdir_in(tamma_core::tool_path::neutral_temp_root().unwrap()).unwrap();
        let excluded_bin = dir.path().join("excluded-bin");
        let valid_bin = dir.path().join("valid-bin");
        for d in [&excluded_bin, &valid_bin] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let shadowed = excluded_bin.join("node");
        std::fs::write(&shadowed, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&shadowed, std::fs::Permissions::from_mode(0o755)).unwrap();

        let valid = valid_bin.join("node");
        std::fs::write(&valid, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&valid, std::fs::Permissions::from_mode(0o755)).unwrap();

        let env = vec![
            (
                "PATH".into(),
                format!("{}:{}", excluded_bin.display(), valid_bin.display()),
            ),
            ("HOME".into(), dir.path().display().to_string()),
        ];
        let excluded = vec![
            PathBuf::from("/usr"),
            PathBuf::from("/bin"),
            PathBuf::from("/opt"),
            PathBuf::from("/sbin"),
            PathBuf::from("/nix"),
            dir.path().join(".tamma"),
            excluded_bin,
        ];
        assert_eq!(
            resolve_system_tool_in_env("node", &env, &excluded, false, false),
            Some(valid)
        );
    }

    #[cfg(unix)]
    #[test]
    fn allows_global_npm_symlink_into_lib_node_modules() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let dir =
            tempfile::tempdir_in(tamma_core::tool_path::neutral_temp_root().unwrap()).unwrap();
        let bin = dir.path().join("bin");
        let npm_cli_dir = dir
            .path()
            .join("lib")
            .join("node_modules")
            .join("npm")
            .join("bin");
        for d in [&bin, &npm_cli_dir] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let target = npm_cli_dir.join("npm-cli.js");
        std::fs::write(&target, "#!/usr/bin/env node\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();

        let link = bin.join("npm");
        symlink("../lib/node_modules/npm/bin/npm-cli.js", &link).unwrap();

        let env = vec![
            ("PATH".into(), bin.display().to_string()),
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
        assert_eq!(
            resolve_system_tool_in_env("npm", &env, &excluded, false, false),
            Some(link)
        );
    }
}

#[cfg(test)]
#[path = "system_tool_lookup_tests.rs"]
mod lookup_tests;
