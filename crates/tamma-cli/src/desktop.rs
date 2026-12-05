//! CLI → Desktop routing (design §7.2, §8).
//!
//! Builds a closed-set `tamma://` route and asks the OS URL handler to open it. Handoff routes
//! (D1-5) carry the sequence cursor the source surface had rendered and the canvas mode:
//! `tamma://workflow/<id>?cursor=<seq>&tab=<mode>`. Desktop's single-instance receiver
//! validates the same closed grammar and resumes its subscription after `cursor`, so nothing
//! is replayed twice and nothing between the two surfaces is lost. If Desktop is not
//! installed the exact route is printed so the user can open it manually.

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

/// Desktop's route identifier grammar: `[A-Za-z0-9][A-Za-z0-9._-]{0,127}`, no `..`. Handoff
/// routes are only minted for ids Desktop will accept verbatim (no percent-encoding).
pub fn is_handoff_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    id.len() <= 128
        && first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !id.contains("..")
}

/// Canonical handoff deep link: `tamma://workflow/<id>?cursor=<seq>&tab=<mode>`.
pub fn handoff_route(workflow_id: &str, cursor: u64, tab: &str) -> Result<String, CliError> {
    if !is_handoff_id(workflow_id) {
        return Err(CliError::usage(
            "workflow id must match [A-Za-z0-9][A-Za-z0-9._-]{0,127} to be handed off",
        ));
    }
    if !matches!(tab, "thread" | "pr" | "diff" | "lawh" | "terminal") {
        return Err(CliError::usage(format!("unknown handoff tab `{tab}`")));
    }
    Ok(format!(
        "tamma://workflow/{workflow_id}?cursor={cursor}&tab={tab}"
    ))
}

/// Direct argv (never a shell string) for the reverse handoff, as Desktop builds it.
pub fn attach_argv(
    workflow_id: &str,
    cursor: Option<u64>,
    pty: Option<&str>,
) -> Result<Vec<String>, CliError> {
    if !is_handoff_id(workflow_id) {
        return Err(CliError::usage("invalid workflow id for attach"));
    }
    let mut argv = vec![
        "tamma".to_owned(),
        "attach".to_owned(),
        workflow_id.to_owned(),
    ];
    if let Some(c) = cursor {
        argv.push("--cursor".into());
        argv.push(c.to_string());
    }
    if let Some(t) = pty {
        if !is_handoff_id(t) {
            return Err(CliError::usage("invalid terminal id for attach"));
        }
        argv.push("--pty".into());
        argv.push(t.to_owned());
    }
    Ok(argv)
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

    #[test]
    fn handoff_routes_carry_cursor_and_tab() {
        assert_eq!(
            handoff_route("wf-01J", 42, "thread").unwrap(),
            "tamma://workflow/wf-01J?cursor=42&tab=thread"
        );
        assert_eq!(
            handoff_route("wf.a_b-c", 0, "diff").unwrap(),
            "tamma://workflow/wf.a_b-c?cursor=0&tab=diff"
        );
        for bad in ["", "-x", "a b", "a/../b", "a..b", "wf?x=1"] {
            assert!(handoff_route(bad, 1, "thread").is_err(), "{bad}");
        }
        assert!(handoff_route(&"x".repeat(129), 1, "thread").is_err());
        assert!(handoff_route("wf", 1, "settings").is_err());
    }

    #[test]
    fn attach_argv_is_direct_and_validated() {
        assert_eq!(
            attach_argv("wf-1", Some(9), Some("term-2")).unwrap(),
            ["tamma", "attach", "wf-1", "--cursor", "9", "--pty", "term-2"]
        );
        assert_eq!(
            attach_argv("wf-1", None, None).unwrap(),
            ["tamma", "attach", "wf-1"]
        );
        assert!(attach_argv("wf-1; rm -rf /", None, None).is_err());
        assert!(attach_argv("wf-1", None, Some("$(x)")).is_err());
    }
}

#[cfg(all(test, windows))]
#[test]
fn explorer_receives_the_encoded_workflow_as_one_argument() {
    use std::ffi::OsStr;
    let url = route(Some("two words")).unwrap();
    let cmd = opener(&url);
    assert_eq!(cmd.get_program(), OsStr::new("explorer.exe"));
    assert_eq!(
        cmd.get_args().collect::<Vec<_>>(),
        [OsStr::new("tamma://workflow/two%20words")]
    );
}
