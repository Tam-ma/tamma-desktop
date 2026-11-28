//! `Open Externally ↗` broker (D5-5 AC5). The webview never gets a shell or
//! opener plugin; it asks for a typed target and the host validates it.

use serde::Deserialize;
use url::Url;

pub const MAX_EXTERNAL_URL_LEN: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExternalTarget {
    /// A web page (Lawh decision, forge PR, app preview) in the default browser.
    Url { url: String },
    /// The native iOS Simulator app (macOS only).
    Simulator,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalError {
    TooLong,
    Malformed,
    SchemeNotAllowed,
    EmbeddedCredentials,
    PlainHttpNotLoopback,
    Unsupported,
    LaunchFailed,
}

impl ExternalError {
    pub fn code(&self) -> &'static str {
        match self {
            ExternalError::TooLong => "EXTERNAL.TOO_LONG",
            ExternalError::Malformed => "EXTERNAL.MALFORMED",
            ExternalError::SchemeNotAllowed => "EXTERNAL.SCHEME_NOT_ALLOWED",
            ExternalError::EmbeddedCredentials => "EXTERNAL.EMBEDDED_CREDENTIALS",
            ExternalError::PlainHttpNotLoopback => "EXTERNAL.PLAIN_HTTP_NOT_LOOPBACK",
            ExternalError::Unsupported => "EXTERNAL.UNSUPPORTED_ON_PLATFORM",
            ExternalError::LaunchFailed => "EXTERNAL.LAUNCH_FAILED",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            ExternalError::TooLong => "URL is too long",
            ExternalError::Malformed => "URL is not valid",
            ExternalError::SchemeNotAllowed => "only https (or loopback http) URLs can be opened",
            ExternalError::EmbeddedCredentials => "URLs may not embed credentials",
            ExternalError::PlainHttpNotLoopback => {
                "plain http is only allowed for localhost previews"
            }
            ExternalError::Unsupported => "this target is not available on this platform",
            ExternalError::LaunchFailed => "the system could not open the target",
        }
    }
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

/// Accept `https://…` anywhere, `http://` only on loopback (dev-server previews).
pub fn validate_url(raw: &str) -> Result<Url, ExternalError> {
    if raw.len() > MAX_EXTERNAL_URL_LEN {
        return Err(ExternalError::TooLong);
    }
    let url = Url::parse(raw).map_err(|_| ExternalError::Malformed)?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ExternalError::EmbeddedCredentials);
    }
    let scheme = url.scheme();
    if scheme != "https" && scheme != "http" {
        return Err(ExternalError::SchemeNotAllowed);
    }
    let host = url.host_str().ok_or(ExternalError::Malformed)?;
    if scheme == "http" && !is_loopback(host) {
        return Err(ExternalError::PlainHttpNotLoopback);
    }
    Ok(url)
}

/// The exact string handed to the OS launcher. `Url` serialization already
/// percent-encodes spaces/quotes/angle brackets; commas are additionally
/// encoded because some Windows launchers treat them as switch separators
/// (e.g. explorer's `/root,` / `/select,`). Servers treat `%2C` like `,`.
pub fn launcher_arg(url: &Url) -> String {
    url.as_str().replace(',', "%2C")
}

/// Launch the validated target with direct argv (no shell interpolation).
pub fn open(target: &ExternalTarget) -> Result<(), ExternalError> {
    use std::process::Command;
    let mut cmd = match target {
        ExternalTarget::Url { url } => {
            let arg = launcher_arg(&validate_url(url)?);
            if cfg!(target_os = "macos") {
                let mut c = Command::new("open");
                c.arg(arg);
                c
            } else if cfg!(windows) {
                // ShellExecute via url.dll hands the URL to the default
                // browser. Never explorer.exe, which parses comma switches.
                let mut c = Command::new("rundll32.exe");
                c.args(["url.dll,FileProtocolHandler", arg.as_str()]);
                c
            } else {
                let mut c = Command::new("xdg-open");
                c.arg(arg);
                c
            }
        }
        ExternalTarget::Simulator => {
            if !cfg!(target_os = "macos") {
                return Err(ExternalError::Unsupported);
            }
            let mut c = Command::new("open");
            c.args(["-a", "Simulator"]);
            c
        }
    };
    cmd.spawn()
        .map(|_| ())
        .map_err(|_| ExternalError::LaunchFailed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_https_and_loopback_http() {
        assert!(validate_url("https://github.com/Tam-ma/tamma-desktop/pull/2").is_ok());
        assert!(validate_url("http://localhost:5173/").is_ok());
        assert!(validate_url("http://127.0.0.1:3000/app").is_ok());
    }

    #[test]
    fn rejects_dangerous_targets() {
        assert_eq!(
            validate_url("http://example.com"),
            Err(ExternalError::PlainHttpNotLoopback)
        );
        assert_eq!(
            validate_url("file:///etc/passwd"),
            Err(ExternalError::SchemeNotAllowed)
        );
        assert_eq!(
            validate_url("javascript:alert(1)"),
            Err(ExternalError::SchemeNotAllowed)
        );
        assert_eq!(
            validate_url("https://user:pw@example.com"),
            Err(ExternalError::EmbeddedCredentials)
        );
        assert_eq!(
            validate_url("smb://host/share"),
            Err(ExternalError::SchemeNotAllowed)
        );
        assert_eq!(
            validate_url(&format!(
                "https://x.dev/{}",
                "a".repeat(MAX_EXTERNAL_URL_LEN)
            )),
            Err(ExternalError::TooLong)
        );
    }

    #[test]
    fn launcher_arg_neutralizes_comma_switches() {
        let url = validate_url("https://x.dev/a,/root,C:%5CWindows?q=1,2").unwrap();
        let arg = launcher_arg(&url);
        assert!(!arg.contains(','), "{arg}");
        assert_eq!(arg, "https://x.dev/a%2C/root%2CC:%5CWindows?q=1%2C2");
        // Serialization always starts with the scheme, so it can never be
        // mistaken for a launcher flag such as `-a` or `/select`.
        assert!(arg.starts_with("https://"));
        let quoted = validate_url("https://x.dev/\"a b\"").unwrap();
        assert!(!launcher_arg(&quoted).contains(['"', ' ']));
    }

    #[test]
    fn deserializes_tagged_targets() {
        let t: ExternalTarget =
            serde_json::from_str(r#"{"kind":"url","url":"https://x.dev"}"#).unwrap();
        assert_eq!(
            t,
            ExternalTarget::Url {
                url: "https://x.dev".into()
            }
        );
        let t: ExternalTarget = serde_json::from_str(r#"{"kind":"simulator"}"#).unwrap();
        assert_eq!(t, ExternalTarget::Simulator);
        assert!(serde_json::from_str::<ExternalTarget>(r#"{"kind":"shell","cmd":"rm"}"#).is_err());
    }
}
