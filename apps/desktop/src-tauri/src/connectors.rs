//! Host-side GitHub CLI (`gh`) detection and explicit-consent sign-in bridge.
//!
//! - [`gh_cli_status`] runs `gh auth status` (NEVER `--show-token`, NEVER `gh auth token`)
//!   to check whether the user already has a GitHub CLI login, with a bounded timeout and
//!   Homebrew/known-location binary resolution so macOS GUI launches find `gh`.
//! - [`connector_connect_gh_cli`] requires explicit `confirmed: true` from the UI prompt,
//!   reads `gh auth token` directly in the native host (with a bounded timeout), and immediately
//!   forwards it to `tammad`'s `connector.account.bind` (which stores it in the connector vault).
//!   The token never crosses into the WebView and is never logged or echoed in errors.

use command_group::CommandGroup;
use serde::Serialize;
use serde_json::Value;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};
use tamma_core::process::Cmd;

use crate::daemon_link::Link;
use crate::daemon_ops::{self, ConnectorSecretInput, DaemonOp};
use crate::ipc::CommandError;
use crate::providers;

const GH_CLI_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CAPTURE_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GhCliStatus {
    pub available: bool,
    pub logged_in: bool,
    pub login: Option<String>,
    pub host: String,
    /// Where `gh` was looked for, when it wasn't found.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub searched: Vec<String>,
}

#[derive(Debug)]
pub enum CommandRunError {
    Spawn(std::io::Error),
    TimedOut,
    Io(std::io::Error),
}

fn err(code: &str, message: impl Into<String>) -> CommandError {
    CommandError {
        code: code.to_owned(),
        message: message.into(),
    }
}

/// Runs `cmd` with a hard deadline, draining stdout and stderr on background threads so large
/// output cannot deadlock pipes, and killing + reaping the child on timeout.
pub fn run_command_with_timeout(
    cmd: &mut Cmd,
    timeout: Duration,
) -> Result<Output, CommandRunError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn_std(|c| c.group_spawn())
        .map_err(CommandRunError::Spawn)?;

    let stdout_pipe = child.inner().stdout.take();
    let stderr_pipe = child.inner().stderr.take();

    let stdout_handle = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(pipe) = stdout_pipe {
            let _ = pipe.take(MAX_CAPTURE_BYTES).read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(pipe) = stderr_pipe {
            let _ = pipe.take(MAX_CAPTURE_BYTES).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        // Retain the leader until the readers finish so its PID cannot be reused
        // as an unrelated process-group ID while a descendant holds a pipe.
        let status = if stdout_handle.is_finished() && stderr_handle.is_finished() {
            child.inner().try_wait()
        } else {
            Ok(None)
        };
        match status {
            Ok(Some(status)) => break status,
            Ok(_) if Instant::now() < deadline => {
                std::thread::sleep(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(10)),
                );
            }
            result => {
                let _ = child.kill();
                // Reap asynchronously. Pipe holders outside the group cannot extend the deadline.
                std::thread::spawn(move || {
                    let _ = child.inner().wait();
                });
                return Err(result
                    .err()
                    .map_or(CommandRunError::TimedOut, CommandRunError::Io));
            }
        }
    };

    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Resolves the `gh` executable using the same known-location search as provider CLI detection
/// (covering Homebrew `/opt/homebrew/bin` and `/usr/local/bin` on macOS Finder launches, plus
/// standard Windows GitHub CLI install directories).
pub fn resolve_gh_binary_in_env(env: &[(String, String)], is_windows: bool) -> Option<PathBuf> {
    if let Some(found) = providers::resolve_executable_in_env("gh", env, is_windows) {
        return Some(found);
    }
    if is_windows {
        let excluded = tamma_core::tool_path::excluded_roots();
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            // Only a local folder, checked like every tool (nobody else can change it).
            let base = env
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(var))
                .and_then(|(_, v)| tamma_core::tool_path::local_folder(v));
            if let Some(base) = base {
                let candidate = base.join("GitHub CLI").join("gh.exe");
                if candidate.is_file()
                    && candidate
                        .parent()
                        .is_some_and(|d| tamma_core::tool_path::usable_entry(d, &excluded))
                    && tamma_core::tool_path::usable_program(&candidate)
                {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn normalize_gh_host(host: Option<&str>) -> Result<String, CommandError> {
    let raw = host
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("github.com");
    let stripped = raw
        .strip_prefix("https://")
        .unwrap_or(raw)
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let valid = !stripped.is_empty()
        && stripped.len() <= 253
        && !stripped.starts_with(['.', '-', ':'])
        && stripped
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'));
    if !valid {
        return Err(err(
            "CONNECTOR.INVALID_HOST",
            "Enter a valid GitHub host name",
        ));
    }
    Ok(stripped)
}

/// Parses `gh auth status` output (never contains a token) into `(logged_in, login)`.
pub fn parse_gh_auth_status(output: &str) -> (bool, Option<String>) {
    for line in output.lines() {
        let trimmed = line.trim();
        // Modern gh CLI: `✓ Logged in to github.com account octocat (keyring)`
        if let Some(idx) = trimmed.find("Logged in to ") {
            let rest = &trimmed[idx + "Logged in to ".len()..];
            if let Some((_, after)) = rest.split_once(" account ") {
                let login = after
                    .split_whitespace()
                    .next()
                    .map(|s| s.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | '.')))
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                return (true, login);
            }
            // Older gh CLI: `✓ Logged in to github.com as octocat (...)`
            if let Some((_, after)) = rest.split_once(" as ") {
                let login = after
                    .split_whitespace()
                    .next()
                    .map(|s| s.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | '.')))
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                return (true, login);
            }
            return (true, None);
        }
    }
    (false, None)
}

fn build_gh_command(gh_bin: &PathBuf, args: &[&str], env: &[(String, String)]) -> Cmd {
    let mut cmd = Cmd::new(gh_bin);
    cmd.args(args);
    // Programs gh starts by name (git, a credential helper) come only from usable folders.
    let path = tamma_core::tool_path::current_path().or_else(|| {
        env.iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
            .map(|(_, v)| v.clone())
            .or_else(|| std::env::var("PATH").ok())
    });
    if let Some(path) = path {
        cmd.env("PATH", tamma_core::tool_path::sanitize(&path));
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
        // Programs gh starts by name (git, a browser helper) never come from the working folder.
        cmd.env(tamma_core::tool_path::NO_CWD_EXE_SEARCH, "1");
    }
    cmd
}

fn check_gh_cli_in_env(host: &str, env: &[(String, String)]) -> GhCliStatus {
    let Some(gh_bin) = resolve_gh_binary_in_env(env, cfg!(windows)) else {
        let searched = providers::search_dirs(env, cfg!(windows))
            .into_iter()
            .map(|d| d.display().to_string())
            .collect();
        return GhCliStatus {
            available: false,
            logged_in: false,
            login: None,
            host: host.to_owned(),
            searched,
        };
    };
    let mut cmd = build_gh_command(&gh_bin, &["auth", "status", "--hostname", host], env);
    match run_command_with_timeout(&mut cmd, GH_CLI_TIMEOUT) {
        Ok(out) => {
            let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
            combined.push('\n');
            combined.push_str(&String::from_utf8_lossy(&out.stderr));
            let (parsed_logged_in, login) = parse_gh_auth_status(&combined);
            GhCliStatus {
                available: true,
                logged_in: out.status.success() && parsed_logged_in,
                login: if out.status.success() { login } else { None },
                host: host.to_owned(),
                searched: Vec::new(),
            }
        }
        Err(_) => GhCliStatus {
            available: false,
            logged_in: false,
            login: None,
            host: host.to_owned(),
            searched: Vec::new(),
        },
    }
}

fn check_gh_cli_sync(host: &str) -> GhCliStatus {
    let mut env: Vec<(String, String)> = std::env::vars().collect();
    tamma_core::tool_path::apply_to_vars(&mut env);
    check_gh_cli_in_env(host, &env)
}

/// Reads the token from `gh auth token` ONLY when `confirmed == true`.
/// The returned wrapper redacts `Debug` output and errors never echo stdout.
pub fn read_gh_token_if_confirmed(
    confirmed: bool,
    host: &str,
) -> Result<ConnectorSecretInput, CommandError> {
    let mut env: Vec<(String, String)> = std::env::vars().collect();
    tamma_core::tool_path::apply_to_vars(&mut env);
    read_gh_token_if_confirmed_in_env(confirmed, host, &env)
}

fn read_gh_token_if_confirmed_in_env(
    confirmed: bool,
    host: &str,
    env: &[(String, String)],
) -> Result<ConnectorSecretInput, CommandError> {
    if !confirmed {
        return Err(err(
            "CONNECTOR.CONSENT_REQUIRED",
            "Confirm before reading your GitHub CLI sign-in",
        ));
    }
    let gh_bin = resolve_gh_binary_in_env(env, cfg!(windows)).ok_or_else(|| {
        err(
            "CONNECTOR.GH_CLI_UNAVAILABLE",
            "GitHub CLI (gh) could not be found on this computer",
        )
    })?;
    let mut cmd = build_gh_command(&gh_bin, &["auth", "token", "--hostname", host], env);
    let out = run_command_with_timeout(&mut cmd, GH_CLI_TIMEOUT).map_err(|e| match e {
        CommandRunError::TimedOut => err(
            "CONNECTOR.GH_CLI_TIMEOUT",
            "GitHub CLI took too long to respond. Try again or paste a token instead.",
        ),
        CommandRunError::Spawn(_) | CommandRunError::Io(_) => err(
            "CONNECTOR.GH_CLI_UNAVAILABLE",
            "GitHub CLI (gh) could not be started on this computer",
        ),
    })?;
    if !out.status.success() {
        return Err(err(
            "CONNECTOR.GH_CLI_NOT_SIGNED_IN",
            "GitHub CLI is not signed in for this host. Sign in with GitHub CLI or paste a token instead.",
        ));
    }
    let token = String::from_utf8(out.stdout).map_err(|_| {
        err(
            "CONNECTOR.GH_CLI_BAD_TOKEN",
            "Could not read a valid token from GitHub CLI",
        )
    })?;
    let trimmed = token.trim().to_owned();
    if trimmed.is_empty() || trimmed.chars().any(|c| c == '\r' || c == '\n') {
        return Err(err(
            "CONNECTOR.GH_CLI_BAD_TOKEN",
            "GitHub CLI did not return a usable token. Paste a fine-grained token instead.",
        ));
    }
    Ok(ConnectorSecretInput::new(trimmed))
}

/// Checks if `gh` is installed and signed in without reading any token.
#[tauri::command]
pub async fn gh_cli_status(host: Option<String>) -> Result<GhCliStatus, CommandError> {
    let host = normalize_gh_host(host.as_deref())?;
    crate::ipc::spawn_blocking(move || check_gh_cli_sync(&host))
        .await
        .map_err(|_| {
            err(
                "CONNECTOR.GH_CLI_UNAVAILABLE",
                "Could not check GitHub CLI status",
            )
        })
}

/// Reads `gh auth token` after explicit user confirmation and stores it directly in the
/// daemon's connector vault via `connector.account.bind`.
#[tauri::command]
pub async fn connector_connect_gh_cli(
    link: Link<'_>,
    confirmed: bool,
    host: Option<String>,
    account_id: Option<String>,
) -> Result<Value, CommandError> {
    if !confirmed {
        return Err(err(
            "CONNECTOR.CONSENT_REQUIRED",
            "Confirm before reading your GitHub CLI sign-in",
        ));
    }
    let host_clean = normalize_gh_host(host.as_deref())?;
    let host_for_read = host_clean.clone();
    let secret =
        crate::ipc::spawn_blocking(move || read_gh_token_if_confirmed(confirmed, &host_for_read))
            .await
            .map_err(|_| {
                err(
                    "CONNECTOR.GH_CLI_UNAVAILABLE",
                    "Could not read GitHub CLI sign-in",
                )
            })??;

    let client = link
        .client()
        .await
        .ok_or_else(|| err("DAEMON.NOT_CONNECTED", "Tamma isn't connected"))?;
    let op = DaemonOp::ConnectorAccountBind {
        account_id,
        kind: "github".to_owned(),
        host: Some(host_clean),
        label: None,
        credential_kind: Some("oauth".to_owned()),
        secret,
        username: None,
        scopes: vec!["repo".to_owned(), "project".to_owned()],
        expected_generation: None,
    };
    daemon_ops::execute_with_client(&client, &op).await
}

#[cfg(test)]
mod tests {
    use super::*;
    // Only the Unix timeout tests start a program.
    #[cfg(unix)]
    use tamma_core::process::Cmd as Command;

    #[test]
    fn parses_modern_and_legacy_gh_auth_status() {
        let modern = "\
github.com
  ✓ Logged in to github.com account octo-alice (keyring)
  - Active account: true
  - Git operations protocol: https
";
        assert_eq!(
            parse_gh_auth_status(modern),
            (true, Some("octo-alice".to_owned()))
        );

        let legacy =
            "github.com\n  ✓ Logged in to github.com as legacy-dev (~/.config/gh/hosts.yml)\n";
        assert_eq!(
            parse_gh_auth_status(legacy),
            (true, Some("legacy-dev".to_owned()))
        );

        let logged_out =
            "You are not logged into any GitHub hosts. Run gh auth login to authenticate.";
        assert_eq!(parse_gh_auth_status(logged_out), (false, None));
    }

    #[test]
    fn refuses_to_read_gh_token_without_confirmation() {
        let err = read_gh_token_if_confirmed(false, "github.com").unwrap_err();
        assert_eq!(err.code, "CONNECTOR.CONSENT_REQUIRED");
    }

    #[test]
    fn validates_gh_host() {
        assert_eq!(normalize_gh_host(None).unwrap(), "github.com");
        assert_eq!(
            normalize_gh_host(Some("https://GHE.Corp.Example/")).unwrap(),
            "ghe.corp.example"
        );
        assert!(normalize_gh_host(Some("bad host name")).is_err());
        assert!(normalize_gh_host(Some("github.com/evil")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_kills_hanging_process() {
        let start = Instant::now();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30"]);
        let err = run_command_with_timeout(&mut cmd, Duration::from_millis(150)).unwrap_err();
        assert!(matches!(err, CommandRunError::TimedOut));
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "hanging process was not killed promptly: {:?}",
            start.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn descendant_pipe_is_bounded_by_deadline() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 3 & exit 0"]);
        let start = Instant::now();
        assert!(matches!(
            run_command_with_timeout(&mut cmd, Duration::from_millis(150)),
            Err(CommandRunError::TimedOut)
        ));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn resolves_gh_outside_inherited_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let local_bin = dir.path().join(".local/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let fake_gh = local_bin.join("gh");
        std::fs::write(
            &fake_gh,
            "#!/bin/sh\necho '✓ Logged in to github.com account finder-user (keyring)'\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Empty PATH simulates a macOS Finder launch without user shell PATH entries.
        let env = vec![
            ("PATH".into(), String::new()),
            ("HOME".into(), dir.path().to_string_lossy().into_owned()),
        ];
        // Note: on machines where /opt/homebrew/bin/gh or /usr/local/bin/gh exists, resolve may
        // find that first; assert that resolution succeeds even with empty PATH.
        let resolved = resolve_gh_binary_in_env(&env, false);
        assert!(
            resolved.is_some(),
            "gh must resolve via known locations even when inherited PATH is empty"
        );
    }

    #[test]
    fn resolves_gh_in_windows_program_files_fallback() {
        let dir =
            tempfile::tempdir_in(tamma_core::tool_path::neutral_temp_root().unwrap()).unwrap();
        let gh_dir = dir.path().join("GitHub CLI");
        std::fs::create_dir_all(&gh_dir).unwrap();
        let gh_exe = gh_dir.join("gh.exe");
        std::fs::write(&gh_exe, b"mz").unwrap();

        let env = vec![
            ("PATH".into(), String::new()),
            (
                "ProgramFiles".into(),
                dir.path().to_string_lossy().into_owned(),
            ),
        ];
        assert_eq!(resolve_gh_binary_in_env(&env, true), Some(gh_exe));
    }
}

#[cfg(all(test, unix))]
#[test]
fn github_helpers_inherit_the_sanitized_process_path_without_an_override() {
    let name = "connectors::github_helpers_inherit_the_sanitized_process_path_without_an_override";
    if crate::daemon_ops::daemon_op_cases::run_in_fixture(name) {
        return;
    }
    let path = std::env::var("PATH").unwrap();
    let binary = PathBuf::from(&path).join("gh");
    let cmd = build_gh_command(&binary, &["auth", "status"], &[]);
    let helpers = cmd
        .get_envs()
        .find(|(key, _)| *key == "PATH")
        .unwrap()
        .1
        .unwrap();
    assert_eq!(helpers, std::ffi::OsStr::new(&path));
    assert_eq!(cmd.get_program(), binary);
    assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["auth", "status"]);
}
