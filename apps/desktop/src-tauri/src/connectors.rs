//! Host-side GitHub CLI (`gh`) detection and explicit-consent sign-in bridge.
//!
//! - [`gh_cli_status`] runs `gh auth status` (NEVER `--show-token`, NEVER `gh auth token`)
//!   to check whether the user already has a GitHub CLI login.
//! - [`connector_connect_gh_cli`] requires explicit `confirmed: true` from the UI prompt,
//!   reads `gh auth token` directly in the native host, and immediately forwards it to
//!   `tammad`'s `connector.account.bind` (which stores it in the connector vault). The token
//!   never crosses into the WebView and is never logged or echoed in errors.

use serde::Serialize;
use serde_json::Value;
use std::process::{Command, Stdio};

use crate::daemon_link::Link;
use crate::daemon_ops::{self, ConnectorSecretInput, DaemonOp};
use crate::ipc::CommandError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GhCliStatus {
    pub available: bool,
    pub logged_in: bool,
    pub login: Option<String>,
    pub host: String,
}

fn err(code: &str, message: impl Into<String>) -> CommandError {
    CommandError {
        code: code.to_owned(),
        message: message.into(),
    }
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

fn check_gh_cli_sync(host: &str) -> GhCliStatus {
    let mut cmd = Command::new("gh");
    cmd.args(["auth", "status", "--hostname", host])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match cmd.output() {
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
            }
        }
        Err(_) => GhCliStatus {
            available: false,
            logged_in: false,
            login: None,
            host: host.to_owned(),
        },
    }
}

/// Reads the token from `gh auth token` ONLY when `confirmed == true`.
/// The returned wrapper redacts `Debug` output and errors never echo stdout.
pub fn read_gh_token_if_confirmed(
    confirmed: bool,
    host: &str,
) -> Result<ConnectorSecretInput, CommandError> {
    if !confirmed {
        return Err(err(
            "CONNECTOR.CONSENT_REQUIRED",
            "Confirm before reading your GitHub CLI sign-in",
        ));
    }
    let mut cmd = Command::new("gh");
    cmd.args(["auth", "token", "--hostname", host])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|_| {
        err(
            "CONNECTOR.GH_CLI_UNAVAILABLE",
            "GitHub CLI (gh) could not be started on this computer",
        )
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
    tokio::task::spawn_blocking(move || check_gh_cli_sync(&host))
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
        tokio::task::spawn_blocking(move || read_gh_token_if_confirmed(confirmed, &host_for_read))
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
}
