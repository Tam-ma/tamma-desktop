//! External browser bridge: one-click pop-out (URL transfer only) and the explicit,
//! single-tab attachment grant for CDP, the extension bridge or Safari WebDriver.
//!
//! A grant binds `(backend, tab_id, origin)` and expires on a monotonic deadline. Any change
//! of tab or origin revokes it: the person must grant again.

use serde::{Deserialize, Serialize};

use super::backend::BackendKind;
use crate::error::{codes, CuError, ErrorKind, Result};
use crate::exec::Invocation;
use crate::redact::strip_url_credentials;

/// Default and maximum grant lifetimes.
pub const DEFAULT_GRANT_TTL_MS: u64 = 15 * 60 * 1000;
pub const MAX_GRANT_TTL_MS: u64 = 4 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalBrowser {
    Chrome,
    Arc,
    Safari,
    SystemDefault,
}

/// What the Desktop executes for a pop-out. Only the URL is transferred; sign-in and
/// password-manager surfaces stay between the browser and the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PopOut {
    pub browser: ExternalBrowser,
    pub invocation: Invocation,
    /// Credential-stripped URL for telemetry.
    pub telemetry_url: String,
    pub transfers: &'static str,
}

/// Builds the platform pop-out invocation (argv, no shell).
pub fn pop_out(url: &str, browser: ExternalBrowser) -> Result<PopOut> {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err(CuError::invalid("only http(s) URLs can be popped out"));
    }
    let invocation = if cfg!(target_os = "macos") {
        match browser {
            ExternalBrowser::Chrome => Invocation::new("open", ["-a", "Google Chrome", url]),
            ExternalBrowser::Arc => Invocation::new("open", ["-a", "Arc", url]),
            ExternalBrowser::Safari => Invocation::new("open", ["-a", "Safari", url]),
            ExternalBrowser::SystemDefault => Invocation::new("open", [url]),
        }
    } else if cfg!(windows) {
        match browser {
            ExternalBrowser::Chrome => Invocation::new("chrome", [url]),
            _ => Invocation::new("explorer", [url]),
        }
    } else {
        match browser {
            ExternalBrowser::Chrome => Invocation::new("google-chrome", [url]),
            _ => Invocation::new("xdg-open", [url]),
        }
    };
    Ok(PopOut {
        browser,
        invocation,
        telemetry_url: strip_url_credentials(url),
        transfers: "url_only",
    })
}

/// A request to attach the agent to one external tab.
#[derive(Debug, Clone, Deserialize)]
pub struct AttachRequest {
    pub backend: BackendKind,
    /// CDP: the local debugging endpoint (`http://127.0.0.1:9222`).
    #[serde(default)]
    pub endpoint: Option<String>,
    pub tab_id: String,
    pub origin: String,
    /// The browser profile the tab lives in (`default` for Chrome's default profile).
    #[serde(default)]
    pub browser_profile: Option<String>,
    /// Set only by the Desktop consent surface.
    #[serde(default)]
    pub approved_by_human: bool,
    #[serde(default)]
    pub ttl_ms: Option<u64>,
}

/// An issued grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttachGrant {
    pub grant_id: String,
    pub backend: BackendKind,
    pub tab_id: String,
    pub origin: String,
    pub thread_id: String,
    pub expires_at_ms: u64,
    pub revoked: bool,
}

fn is_loopback_endpoint(endpoint: &str) -> bool {
    let lower = endpoint.to_ascii_lowercase();
    let Some(rest) = ["http://", "ws://"]
        .iter()
        .find_map(|p| lower.strip_prefix(p))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p),
        None => return false,
    };
    let port_ok = port.parse::<u16>().is_ok_and(|p| p >= 1024);
    port_ok && matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

fn valid_origin(origin: &str) -> bool {
    super::backend::origin_of(origin) == origin && origin != "null"
}

/// Validates an attachment request before a grant is issued.
pub fn validate_attach(req: &AttachRequest) -> Result<()> {
    if !req.approved_by_human {
        return Err(CuError::forbidden(
            codes::GRANT_REQUIRED,
            "attaching to an external tab requires an explicit grant from the person",
        ));
    }
    if !req.backend.is_external() {
        return Err(CuError::invalid(
            "the in-app child WebView does not use external attachment",
        ));
    }
    if req.tab_id.is_empty() || req.tab_id.len() > 128 {
        return Err(CuError::invalid("tab_id must be 1-128 characters"));
    }
    if !valid_origin(&req.origin) {
        return Err(CuError::invalid(
            "origin must be an http(s) `scheme://host[:port]` without a path",
        ));
    }
    if req.backend == BackendKind::CdpChromium {
        if req.browser_profile.as_deref() == Some("default") {
            return Err(CuError::new(
                ErrorKind::Forbidden,
                codes::DEBUG_PROFILE_REFUSED,
                "Chrome restricts remote debugging of its default profile; use a dedicated debug profile or the extension bridge",
            ));
        }
        match req.endpoint.as_deref() {
            Some(e) if is_loopback_endpoint(e) => {}
            _ => {
                return Err(CuError::invalid(
                    "CDP attachment requires a local loopback endpoint on an unprivileged port",
                ))
            }
        }
    }
    if req.ttl_ms.is_some_and(|t| t == 0 || t > MAX_GRANT_TTL_MS) {
        return Err(CuError::invalid("ttl_ms must be between 1 ms and 4 hours"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(backend: BackendKind) -> AttachRequest {
        AttachRequest {
            backend,
            endpoint: Some("http://127.0.0.1:9222".into()),
            tab_id: "t1".into(),
            origin: "https://app.test".into(),
            browser_profile: Some("debug".into()),
            approved_by_human: true,
            ttl_ms: None,
        }
    }

    #[test]
    fn grant_rules() {
        assert!(validate_attach(&req(BackendKind::CdpChromium)).is_ok());
        let mut r = req(BackendKind::CdpChromium);
        r.approved_by_human = false;
        assert_eq!(validate_attach(&r).unwrap_err().code, codes::GRANT_REQUIRED);
        let mut r = req(BackendKind::CdpChromium);
        r.browser_profile = Some("default".into());
        assert_eq!(
            validate_attach(&r).unwrap_err().code,
            codes::DEBUG_PROFILE_REFUSED
        );
        let mut r = req(BackendKind::CdpChromium);
        r.endpoint = Some("http://10.0.0.5:9222".into());
        assert!(validate_attach(&r).is_err());
        let mut r = req(BackendKind::ExtensionTab);
        r.origin = "https://app.test/path".into();
        assert!(validate_attach(&r).is_err());
    }

    #[test]
    fn pop_out_transfers_url_only() {
        let p = pop_out("https://u:pw@app.test/?code=1", ExternalBrowser::Safari).unwrap();
        assert_eq!(p.telemetry_url, "https://app.test/?code=[REDACTED]");
        assert_eq!(p.transfers, "url_only");
        assert!(pop_out("javascript:alert(1)", ExternalBrowser::Chrome).is_err());
    }
}
