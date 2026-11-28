//! CLI → Desktop routing (design §7.2, §8).
//!
//! Builds a closed-set `tamma://` route and asks the OS URL handler to open it. The full
//! attach / control-lease handoff (`session.handoff.*`) lands with D1-5; until then this is the
//! launcher half: if Desktop is not installed the exact route is printed so the user can open
//! it manually.

use std::process::{Command, Stdio};

use crate::exit::CliError;

/// Longest workflow id accepted in a route (mirrors the tag value limit).
const MAX_ID_LEN: usize = 256;

/// Percent-encodes everything outside RFC 3986 unreserved characters.
fn encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `tamma://workflow/<id>` for a workflow, `tamma://inbox` otherwise.
pub fn route(workflow: Option<&str>) -> Result<String, CliError> {
    match workflow {
        None => Ok("tamma://inbox".to_owned()),
        Some(id) => {
            if id.is_empty() || id.len() > MAX_ID_LEN || id.chars().any(char::is_control) {
                return Err(CliError::usage(format!(
                    "workflow id must be 1-{MAX_ID_LEN} printable characters"
                )));
            }
            Ok(format!("tamma://workflow/{}", encode_segment(id)))
        }
    }
}

/// Hands `url` to the platform URL opener (never through a shell).
pub fn launch(url: &str) -> Result<(), CliError> {
    let mut cmd = opener(url);
    let status = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| launch_error(url, &e.to_string()))?;
    if status.success() {
        Ok(())
    } else {
        Err(launch_error(url, &format!("opener exited with {status}")))
    }
}

fn launch_error(url: &str, why: &str) -> CliError {
    CliError::internal(format!(
        "could not launch TammaDesktop ({why}). Open {url} manually, or install TammaDesktop \
         and register the tamma:// handler"
    ))
}

#[cfg(target_os = "macos")]
fn opener(url: &str) -> Command {
    let mut c = Command::new("open");
    c.arg(url);
    c
}

#[cfg(windows)]
fn opener(url: &str) -> Command {
    // `explorer.exe <url>` dispatches to the registered protocol handler without `cmd /c`.
    let mut c = Command::new("explorer.exe");
    c.arg(url);
    c
}

#[cfg(not(any(target_os = "macos", windows)))]
fn opener(url: &str) -> Command {
    let mut c = Command::new("xdg-open");
    c.arg(url);
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_are_closed_and_encoded() {
        assert_eq!(route(None).unwrap(), "tamma://inbox");
        assert_eq!(route(Some("wf-01J")).unwrap(), "tamma://workflow/wf-01J");
        assert_eq!(
            route(Some("a b/../c?x=1")).unwrap(),
            "tamma://workflow/a%20b%2F..%2Fc%3Fx%3D1"
        );
        assert!(route(Some("")).is_err());
        assert!(route(Some("a\nb")).is_err());
        assert!(route(Some(&"x".repeat(300))).is_err());
    }
}
