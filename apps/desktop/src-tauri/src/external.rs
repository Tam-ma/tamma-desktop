//! `Open Externally ↗` broker (D5-5 AC5). The webview never gets a shell or
//! opener plugin; it asks for a typed target and the host validates it.

use crate::daemon_link::DaemonLink;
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
    OriginNotAllowed,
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
            ExternalError::OriginNotAllowed => "EXTERNAL.ORIGIN_NOT_ALLOWED",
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
            ExternalError::OriginNotAllowed => "this browser destination is not allowed",
            ExternalError::Unsupported => "this target is not available on this platform",
            ExternalError::LaunchFailed => "the system could not open the target",
        }
    }
}

/// `extra_origins`: the configured portal (the same TAMMA_AUTH_URL override as the device
/// flow) and, while a Tamma AI sign-in is pending, the origin of its verification link (the
/// sign-in service, which tammad pinned to the issuer named by the portal).
fn validate_url(raw: &str, extra_origins: &[&str]) -> Result<Url, ExternalError> {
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
    if scheme == "http" {
        return if matches!(host, "127.0.0.1" | "localhost") {
            Ok(url)
        } else {
            Err(ExternalError::PlainHttpNotLoopback)
        };
    }
    let configured = |origin: &Url| {
        extra_origins
            .iter()
            .filter_map(|raw| Url::parse(raw.trim()).ok())
            .filter(|o| o.scheme() == "https")
            .any(|o| o.origin() == origin.origin())
    };
    let allowed = url.port().is_none()
        && matches!(
            host,
            "desktop.tamma.dev"
                | "tamma.dev"
                | "github.com"
                | "cli.github.com"
                | "claude.ai"
                | "code.claude.com"
                | "docs.cursor.com"
                | "opencode.ai"
                | "antigravity.google"
                | "console.typesafe.ai"
                | "git-scm.com"
                | "nodejs.org"
                | "docs.npmjs.com"
                | "pnpm.io"
                | "yarnpkg.com"
                | "bun.sh"
                | "www.rust-lang.org"
                | "www.python.org"
                | "docs.astral.sh"
                | "www.chromium.org"
        );
    if !allowed && !configured(&url) {
        return Err(ExternalError::OriginNotAllowed);
    }
    Ok(url)
}

/// Origins a `brain.status` answer vouches for: the identity portal, and the verification
/// link of a pending sign-in (only while it is pending).
fn sign_in_origins(status: &serde_json::Value) -> Vec<&str> {
    let mut out: Vec<&str> = status["auth_url"].as_str().into_iter().collect();
    let login = &status["active_login"];
    if login["status"] == "pending" {
        out.extend(login["verification_uri"].as_str());
    }
    out
}

/// The exact string handed to the OS launcher. `Url` serialization already
/// percent-encodes spaces/quotes/angle brackets; commas are additionally
/// encoded because some Windows launchers treat them as switch separators
/// (e.g. explorer's `/root,` / `/select,`). Servers treat `%2C` like `,`.
pub fn launcher_arg(url: &Url) -> String {
    url.as_str().replace(',', "%2C")
}

/// Launch the validated target with direct argv (no shell interpolation).
pub async fn open(target: &ExternalTarget, link: &DaemonLink) -> Result<(), ExternalError> {
    open_with(target, link, open_recorded, || {
        tamma_core::process::Cmd::new("open")
            .args(["-a", "Simulator"])
            .spawn()
            .map(|_| ())
    })
    .await
}

/// Records opening `url` as the person's act (`human.channel`: they asked for it), before it
/// opens: the system's opener and one argument, never the URL.
fn record_open(launcher: &str, url: &str) {
    tamma_core::act_own::record(tamma_core::process::started(
        launcher,
        &[url.to_owned()],
        None,
        Some("human.channel"),
    ));
}

/// macOS: records the act as `open` (what LaunchServices does for it), then hands `url` to
/// LaunchServices from this process. No program starts with the URL in its arguments, where any
/// process on this computer could read it (an agent's sandboxed command included, through
/// `sysctl KERN_PROCARGS2`), and with it a sign-in's `state`.
#[cfg(target_os = "macos")]
fn open_recorded(url: String) -> std::io::Result<()> {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};
    record_open("open", &url);
    let opened = NSURL::URLWithString(&NSString::from_str(&url))
        .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url));
    opened
        .then_some(())
        .ok_or_else(|| std::io::Error::other("the system did not open the link"))
}

/// Hands `url` to the OS launcher, first recording the act. Linux turns run in their own pid
/// namespace and Windows has no OS sandbox for commands, so the URL in the launcher's arguments
/// is no secret from a turn there that it isn't already.
#[cfg(not(target_os = "macos"))]
fn open_recorded(url: String) -> std::io::Result<()> {
    record_open(
        if cfg!(windows) {
            "explorer"
        } else {
            "xdg-open"
        },
        &url,
    );
    #[allow(clippy::disallowed_methods)] // Recorded just above.
    let opened = open::that_detached(url);
    opened
}

pub(crate) async fn open_with(
    target: &ExternalTarget,
    link: &DaemonLink,
    open_url: impl FnOnce(String) -> std::io::Result<()>,
    open_simulator: impl FnOnce() -> std::io::Result<()>,
) -> Result<(), ExternalError> {
    match target {
        ExternalTarget::Url { url } => {
            let validated = match validate_url(url, &[]) {
                Err(ExternalError::OriginNotAllowed) => {
                    // A separately launched daemon may have a different TAMMA_AUTH_URL
                    // from the desktop process. Ask the same service that starts sign-in.
                    let client = link.client().await.ok_or(ExternalError::OriginNotAllowed)?;
                    let status = client
                        .call("brain.status", serde_json::json!({}))
                        .await
                        .map_err(|_| ExternalError::OriginNotAllowed)?;
                    validate_url(url, &sign_in_origins(&status))?
                }
                result => result?,
            };
            open_url(launcher_arg(&validated)).map_err(|_| ExternalError::LaunchFailed)
        }
        ExternalTarget::Simulator if cfg!(target_os = "macos") => {
            open_simulator().map_err(|_| ExternalError::LaunchFailed)
        }
        ExternalTarget::Simulator => Err(ExternalError::Unsupported),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review of #580 (round 5): every link the Desktop opens is recorded as the person's act
    /// first (`docs/spec/ACT-EVENTS.md`: `external::open_recorded` "records the act"). On macOS
    /// it now hands the link to `NSWorkspace` and records nothing. The link is not a link, so
    /// nothing opens.
    #[cfg(target_os = "macos")]
    #[test]
    fn rev580r5_a_link_opened_on_macos_is_recorded_as_the_persons_act() {
        // The sink is process-wide and other tests in this binary start programs while it is
        // in, so count only this test's `open` act.
        let _l = tamma_core::act_own::test_lock();
        let (guard, seen) = tamma_core::act_own::collect();
        let _ = open_recorded("this is not a link, so nothing opens".to_owned());
        assert!(tamma_core::act_own::flush());
        drop(guard);
        let opened = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.payload["program"] == "open")
            .count();
        assert_eq!(opened, 1, "an opened link was not recorded");
    }

    #[test]
    fn allows_only_known_hosts_loopback_and_the_configured_origin() {
        let configured: &[&str] = &["https://portal.example:8443"];
        for url in [
            "https://desktop.tamma.dev/device?user_code=AB-CD",
            "https://tamma.dev",
            "https://github.com/login/device",
            "https://cli.github.com/",
            "https://claude.ai",
            "https://code.claude.com/docs/en/setup",
            "https://docs.cursor.com/cli/overview",
            "https://opencode.ai",
            "https://antigravity.google/docs/getting-started",
            "https://console.typesafe.ai/settings/keys",
            "https://git-scm.com/downloads/mac",
            "https://nodejs.org/en/download",
            "https://docs.npmjs.com/downloading-and-installing-node-js-and-npm",
            "https://pnpm.io/installation",
            "https://yarnpkg.com/getting-started/install",
            "https://bun.sh/docs/installation",
            "https://www.rust-lang.org/tools/install",
            "https://www.python.org/downloads/",
            "https://docs.astral.sh/uv/getting-started/installation/",
            "https://www.chromium.org/getting-involved/download-chromium/",
            "http://127.0.0.1:3000/app",
            "http://localhost:5173",
            "https://portal.example:8443/device",
        ] {
            assert!(validate_url(url, configured).is_ok(), "{url}");
        }
        for url in [
            "http://github.com",
            "http://git-scm.com/downloads",
            "https://git-scm.com.evil.com/downloads",
            "https://nodejs.org:8443/en/download",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/plain,test",
            "tamma://device",
            "https://evil.com",
            "https://desktop.tamma.dev.evil.com",
            "https://console.typesafe.ai.evil.com",
            "http://console.typesafe.ai/settings/keys",
            "https://console.typesafe.ai:8443/settings/keys",
            "https://user@desktop.tamma.dev",
            "https://github.com@evil.com",
            "https://user:pw@github.com",
            "https://gіthub.com",
            "https://github.com:8443",
            "https://portal.example",
            "http://portal.example:8443",
            "http://localhost.evil.com",
            "http://[::1]",
            "http://127.0.0.2",
            "invalid",
        ] {
            assert!(validate_url(url, configured).is_err(), "{url}");
        }
        assert_eq!(
            validate_url(&"a".repeat(MAX_EXTERNAL_URL_LEN + 1), &[]),
            Err(ExternalError::TooLong)
        );
    }

    #[test]
    fn a_pending_sign_in_opens_its_sign_in_service_and_nothing_else() {
        let pending = serde_json::json!({
            "auth_url": "https://desktop.tamma.dev",
            "active_login": {
                "status": "pending",
                "verification_uri": "https://auth.example.org/activate",
            },
        });
        let origins = sign_in_origins(&pending);
        assert!(validate_url(
            "https://auth.example.org/activate?user_code=AB-CD",
            &origins
        )
        .is_ok());
        for url in [
            "https://auth.example.org.evil.com/activate",
            "https://auth.example.org:8443/activate",
            "http://auth.example.org/activate",
            "https://evil.example/activate",
        ] {
            assert!(validate_url(url, &origins).is_err(), "{url}");
        }
        // Once the sign-in is no longer pending, its service is not allowed any more.
        let done = serde_json::json!({
            "auth_url": "https://desktop.tamma.dev",
            "active_login": {"status": "completed", "verification_uri": "https://auth.example.org/activate"},
        });
        assert!(
            validate_url("https://auth.example.org/activate", &sign_in_origins(&done)).is_err()
        );
        // A plain-http verification origin never widens the list.
        let plain = serde_json::json!({
            "active_login": {"status": "pending", "verification_uri": "http://auth.example.org/activate"},
        });
        assert!(validate_url(
            "https://auth.example.org/activate",
            &sign_in_origins(&plain)
        )
        .is_err());
    }

    #[test]
    fn launcher_arg_neutralizes_comma_switches() {
        let url = validate_url("https://github.com/a,/root,C:%5CWindows?q=1,2", &[]).unwrap();
        let arg = launcher_arg(&url);
        assert!(!arg.contains(','), "{arg}");
        assert_eq!(arg, "https://github.com/a%2C/root%2CC:%5CWindows?q=1%2C2");
        // Serialization always starts with the scheme, so it can never be
        // mistaken for a launcher flag such as `-a` or `/select`.
        assert!(arg.starts_with("https://"));
        let quoted = validate_url("https://github.com/\"a b\"", &[]).unwrap();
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
