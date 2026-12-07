//! Tamma Desktop as a public client of an OpenID Connect sign-in service (an OpenAuth issuer
//! such as Hamza Labs Auth).
//!
//! The identity portal says whether the service is on (`GET /api/v1/sign-in/config`) and
//! names the issuer and Desktop's client id. Nothing here is hard-coded.
//!
//! * Sign-in is the RFC 8628 device code flow at the service (`device_authorization_endpoint`
//!   and `token_endpoint` from `<issuer>/.well-known/openid-configuration`). Desktop is a
//!   public client: no client secret.
//! * The service's access token is never stored: it goes once to the portal
//!   (`POST /api/v1/device/oidc/exchange`), which verifies it and issues the Tamma seat.
//! * The service's refresh token lives only in the OS keychain ([`IssuerVault`]). It rotates
//!   on every use. A refused one (`invalid_grant`: expired, revoked, or reused, which revokes
//!   the whole family) is deleted and the person signs in again. A `503` or a lost answer
//!   keeps it (the service did not spend it, or will answer the same within its grace window).
//! * Logs carry closed codes only: never a token, code, host or email.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::header::{HeaderValue, ACCEPT, CACHE_CONTROL};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::auth_flow::DeviceStartResponse;
use crate::client::{is_loopback, read_bounded, transport_reason};
use crate::error::{BrainClientError, BrainResult};

/// RFC 8628 grant type.
pub const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// Scopes asked for at the device authorization endpoint (`offline_access`: a refresh token).
pub const DEVICE_SCOPE: &str = "openid offline_access";
/// The one keychain entry that holds the service's refresh token.
pub const VAULT_KEY: &str = "oidc-refresh";
/// Largest response accepted from the service.
const MAX_ISSUER_RESPONSE_BYTES: usize = 64 * 1024;
/// Longest accepted token value.
const MAX_TOKEN_CHARS: usize = 16 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

// ── portal config ───────────────────────────────────────────────────────────────────────────

/// `GET /api/v1/sign-in/config`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SignInConfig {
    #[serde(default)]
    pub oidc: Option<OidcClientConfig>,
}

/// The sign-in service Desktop uses, as the portal names it.
#[derive(Debug, Clone, Deserialize)]
pub struct OidcClientConfig {
    pub issuer: String,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    /// The loopback redirect (127.0.0.1) is allowed. Desktop uses the device code flow either
    /// way; the loopback flow is not built yet.
    #[serde(default)]
    pub loopback: bool,
}

// ── keychain vault ──────────────────────────────────────────────────────────────────────────

/// Where the service's refresh token is kept: the OS keychain in tammad, memory in tests.
/// Implementations never log the value.
pub trait IssuerVault: Send + Sync + std::fmt::Debug {
    fn get(&self, key: &str) -> BrainResult<Option<Zeroizing<String>>>;
    fn set(&self, key: &str, value: &str) -> BrainResult<()>;
    /// Deleting a missing entry succeeds.
    fn delete(&self, key: &str) -> BrainResult<()>;
}

/// No vault: nothing is kept, so every sign-in is a full sign-in. The default.
#[derive(Debug, Default)]
pub struct NoVault;

impl IssuerVault for NoVault {
    fn get(&self, _key: &str) -> BrainResult<Option<Zeroizing<String>>> {
        Ok(None)
    }
    fn set(&self, _key: &str, _value: &str) -> BrainResult<()> {
        Ok(())
    }
    fn delete(&self, _key: &str) -> BrainResult<()> {
        Ok(())
    }
}

/// In-memory vault for tests.
#[derive(Default)]
pub struct MemoryVault(Mutex<HashMap<String, Zeroizing<String>>>);

impl std::fmt::Debug for MemoryVault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryVault").finish_non_exhaustive()
    }
}

impl MemoryVault {
    fn lock(&self) -> BrainResult<std::sync::MutexGuard<'_, HashMap<String, Zeroizing<String>>>> {
        self.0
            .lock()
            .map_err(|_| BrainClientError::Local("vault lock".into()))
    }
}

impl IssuerVault for MemoryVault {
    fn get(&self, key: &str) -> BrainResult<Option<Zeroizing<String>>> {
        Ok(self.lock()?.get(key).cloned())
    }
    fn set(&self, key: &str, value: &str) -> BrainResult<()> {
        self.lock()?
            .insert(key.to_owned(), Zeroizing::new(value.to_owned()));
        Ok(())
    }
    fn delete(&self, key: &str) -> BrainResult<()> {
        self.lock()?.remove(key);
        Ok(())
    }
}

/// What the vault entry holds: the refresh token and the issuer and client it belongs to.
#[derive(Serialize, Deserialize)]
struct StoredRefresh {
    iss: String,
    cid: String,
    rt: String,
}

impl Drop for StoredRefresh {
    fn drop(&mut self) {
        use zeroize::Zeroize as _;
        self.rt.zeroize();
    }
}

// ── issuer client ───────────────────────────────────────────────────────────────────────────

/// The service's endpoints, from its discovery document.
#[derive(Debug, Clone)]
pub struct IssuerEndpoints {
    pub token: String,
    pub device_authorization: String,
}

/// Tokens from the token endpoint. Wiped on drop; never shown.
pub struct IssuerTokens {
    pub access_token: Zeroizing<String>,
    pub refresh_token: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for IssuerTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuerTokens")
            .field("refresh_token", &self.refresh_token.is_some())
            .finish_non_exhaustive()
    }
}

/// One device-code poll.
#[derive(Debug)]
pub enum IssuerPoll {
    Pending,
    SlowDown(Option<u64>),
    Denied,
    Expired,
    Tokens(IssuerTokens),
}

/// Why a refresh did not give new tokens.
#[derive(Debug)]
pub enum RefreshFailure {
    /// `invalid_grant`: expired, revoked, or reused (the family is revoked). Sign in again.
    Rejected,
    /// The service is busy or unreachable, or the answer was lost: keep the token.
    Retry(BrainClientError),
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    token_endpoint: String,
    #[serde(default)]
    device_authorization_endpoint: Option<String>,
}

#[derive(Deserialize)]
struct DeviceAuthorization {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[serde(default)]
    verification_uri_complete: Option<String>,
    expires_in: u64,
    #[serde(default)]
    interval: Option<u64>,
}

#[derive(Deserialize)]
struct TokenBody {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct OAuthError {
    error: String,
    #[serde(default)]
    interval: Option<u64>,
}

/// A public client of one issuer. Requests go through the shared pooled client (no redirects).
#[derive(Clone)]
pub struct IssuerClient {
    http: reqwest::Client,
    /// The validated issuer, compared exactly with the discovery document and the vault entry.
    issuer: String,
    /// `issuer`, parsed once by [`IssuerClient::new`]. Endpoints must share its origin.
    issuer_url: reqwest::Url,
    client_id: String,
    allow_insecure_http: bool,
}

impl std::fmt::Debug for IssuerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuerClient").finish_non_exhaustive()
    }
}

/// An `https://` issuer (plain `http://` only for loopback, or when insecure HTTP is allowed
/// for development), with no credentials, query or fragment. Trailing slashes are dropped.
pub fn validate_issuer(raw: &str, allow_insecure_http: bool) -> BrainResult<String> {
    parse_issuer(raw, allow_insecure_http).map(|(s, _)| s)
}

/// [`validate_issuer`], also returning the parsed URL of the returned string.
fn parse_issuer(raw: &str, allow_insecure_http: bool) -> BrainResult<(String, reqwest::Url)> {
    let bad = |why: &str| BrainClientError::InvalidUrl(format!("sign-in service {why}"));
    let mut s = raw.trim();
    while let Some(rest) = s.strip_suffix('/') {
        s = rest;
    }
    if s.is_empty() || s.len() > 512 {
        return Err(bad("must be 1-512 characters"));
    }
    let url = reqwest::Url::parse(s).map_err(|_| bad("is not a URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("must not embed credentials"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(bad("must not carry a query or fragment"));
    }
    let host = url.host_str().ok_or_else(|| bad("must name a host"))?;
    match url.scheme() {
        "https" => {}
        "http" if is_loopback(host) || allow_insecure_http => {}
        _ => return Err(bad("must use https://")),
    }
    Ok((s.to_owned(), url))
}

fn valid_client_id(v: &str) -> bool {
    !v.is_empty() && v.len() <= 255 && v.bytes().all(|b| b > 0x20 && b != 0x7f)
}

fn valid_token(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= MAX_TOKEN_CHARS
        && !v.chars().any(|c| c.is_whitespace() || c.is_control())
}

impl IssuerClient {
    /// A client for the issuer the portal named. Fails closed on a bad issuer or client id.
    pub fn new(
        http: reqwest::Client,
        cfg: &OidcClientConfig,
        allow_insecure_http: bool,
    ) -> BrainResult<Self> {
        let (issuer, issuer_url) = parse_issuer(&cfg.issuer, allow_insecure_http)?;
        let client_id = cfg
            .client_id
            .as_deref()
            .map(str::trim)
            .filter(|c| valid_client_id(c))
            .ok_or_else(|| BrainClientError::Protocol("sign-in config: no client id".into()))?
            .to_owned();
        Ok(IssuerClient {
            http,
            issuer,
            issuer_url,
            client_id,
            allow_insecure_http,
        })
    }

    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    /// An endpoint from the discovery document: on the issuer's origin, never elsewhere.
    fn same_origin(&self, raw: &str) -> BrainResult<String> {
        let bad = || BrainClientError::Protocol("discovery: endpoint off the issuer".into());
        let url = reqwest::Url::parse(raw).map_err(|_| bad())?;
        if url.origin() != self.issuer_url.origin()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(bad());
        }
        if url.scheme() != "https" && !self.allow_insecure_http {
            let loopback = url.host_str().is_some_and(is_loopback);
            if !loopback {
                return Err(bad());
            }
        }
        Ok(url.to_string())
    }

    /// `GET <issuer>/.well-known/openid-configuration`. The document must name this issuer,
    /// and the token and device endpoints must be on its origin.
    pub async fn discover(&self) -> BrainResult<IssuerEndpoints> {
        let resp = self
            .http
            .get(format!("{}/.well-known/openid-configuration", self.issuer))
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|e| BrainClientError::Transport(transport_reason(&e)))?;
        let status = resp.status();
        let bytes = read_bounded(resp, MAX_ISSUER_RESPONSE_BYTES).await?;
        if !status.is_success() {
            return Err(BrainClientError::Api {
                status: status.as_u16(),
                code: None,
                message: "discovery".into(),
                retry_after_ms: None,
            });
        }
        let doc: Discovery = serde_json::from_slice(&bytes)
            .map_err(|_| BrainClientError::Protocol("discovery: unexpected document".into()))?;
        if doc.issuer.trim_end_matches('/') != self.issuer {
            return Err(BrainClientError::Protocol(
                "discovery: issuer mismatch".into(),
            ));
        }
        let device = doc.device_authorization_endpoint.ok_or_else(|| {
            BrainClientError::Protocol("discovery: no device authorization".into())
        })?;
        Ok(IssuerEndpoints {
            token: self.same_origin(&doc.token_endpoint)?,
            device_authorization: self.same_origin(&device)?,
        })
    }

    /// `POST device_authorization_endpoint` (RFC 8628 §3.1). Returned in the portal's start
    /// shape so the same checks and view apply.
    pub async fn device_authorize(&self, ep: &IssuerEndpoints) -> BrainResult<DeviceStartResponse> {
        let form = [
            ("client_id", self.client_id.as_str()),
            ("scope", DEVICE_SCOPE),
        ];
        let (status, bytes) = self
            .post_form(&ep.device_authorization, &form, false)
            .await?;
        if !(200..300).contains(&status) {
            return Err(oauth_api_error(status, &bytes));
        }
        let DeviceAuthorization {
            device_code,
            user_code,
            verification_uri,
            verification_uri_complete,
            expires_in,
            interval,
        } = serde_json::from_slice(&bytes).map_err(|_| {
            BrainClientError::Protocol("device_authorization: unexpected response".into())
        })?;
        // Both links must be on the service's own origin: Desktop opens them in the browser.
        let off_origin = |_| {
            BrainClientError::InvalidUrl("verification link must be on the sign-in origin".into())
        };
        let complete = verification_uri_complete.unwrap_or_else(|| verification_uri.clone());
        self.same_origin(&verification_uri).map_err(off_origin)?;
        self.same_origin(&complete).map_err(off_origin)?;
        Ok(DeviceStartResponse {
            device_code,
            user_code,
            verification_uri_complete: complete,
            verification_uri,
            expires_in,
            interval: interval.unwrap_or(5),
        })
    }

    /// One device-code poll at the token endpoint (RFC 8628 §3.4).
    pub async fn poll_device(
        &self,
        ep: &IssuerEndpoints,
        device_code: &str,
    ) -> BrainResult<IssuerPoll> {
        let form = [
            ("grant_type", DEVICE_CODE_GRANT),
            ("device_code", device_code),
            ("client_id", self.client_id.as_str()),
        ];
        let (status, bytes) = self.post_form(&ep.token, &form, false).await?;
        if (200..300).contains(&status) {
            return tokens_from(&bytes).map(IssuerPoll::Tokens);
        }
        if status == 400 || status == 401 {
            if let Ok(e) = serde_json::from_slice::<OAuthError>(&bytes) {
                return Ok(match e.error.as_str() {
                    "authorization_pending" => IssuerPoll::Pending,
                    "slow_down" => IssuerPoll::SlowDown(e.interval),
                    "access_denied" => IssuerPoll::Denied,
                    // An unknown or used code is as good as expired.
                    "expired_token" | "invalid_grant" => IssuerPoll::Expired,
                    _ => return Err(oauth_api_error(status, &bytes)),
                });
            }
        }
        Err(oauth_api_error(status, &bytes))
    }

    /// `grant_type=refresh_token`. The token is single-use: a new one comes back.
    pub async fn refresh(
        &self,
        ep: &IssuerEndpoints,
        refresh_token: &str,
    ) -> Result<IssuerTokens, RefreshFailure> {
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", self.client_id.as_str()),
        ];
        let (status, bytes) = self
            .post_form(&ep.token, &form, true)
            .await
            .map_err(RefreshFailure::Retry)?;
        if (200..300).contains(&status) {
            return tokens_from(&bytes).map_err(RefreshFailure::Retry);
        }
        let rejected = (status == 400 || status == 401)
            && serde_json::from_slice::<OAuthError>(&bytes)
                .is_ok_and(|e| matches!(e.error.as_str(), "invalid_grant" | "invalid_client"));
        if rejected {
            return Err(RefreshFailure::Rejected);
        }
        Err(RefreshFailure::Retry(oauth_api_error(status, &bytes)))
    }

    /// The stored refresh token, if the vault holds one for this issuer and client.
    pub fn stored_refresh(&self, vault: &dyn IssuerVault) -> Option<Zeroizing<String>> {
        let raw = match vault.get(VAULT_KEY) {
            Ok(Some(v)) => v,
            Ok(None) => return None,
            Err(e) => {
                tracing::warn!(code = %e.stable_code(), "sign-in service vault read failed");
                return None;
            }
        };
        let s: StoredRefresh = serde_json::from_str(&raw).ok()?;
        (s.iss == self.issuer && s.cid == self.client_id && valid_token(&s.rt))
            .then(|| Zeroizing::new(s.rt.clone()))
    }

    /// Keeps the (rotated) refresh token in the vault.
    pub fn store_refresh(&self, vault: &dyn IssuerVault, rt: &str) -> BrainResult<()> {
        let s = StoredRefresh {
            iss: self.issuer.clone(),
            cid: self.client_id.clone(),
            rt: rt.to_owned(),
        };
        // Three `String` fields always serialize; the JSON is wiped on drop like `s.rt`. The
        // vault write can fail (a locked or missing keychain), and the caller logs that.
        let json = Zeroizing::new(
            serde_json::to_string(&s).expect("a StoredRefresh holds only three Strings"),
        );
        vault.set(VAULT_KEY, &json)
    }

    /// `(status, body)` of a form POST. With `single_use`, a failure after sending is
    /// `OutcomeUnknown` (the service may have acted on it).
    async fn post_form(
        &self,
        url: &str,
        form: &[(&str, &str)],
        single_use: bool,
    ) -> BrainResult<(u16, Zeroizing<Vec<u8>>)> {
        let resp = self
            .http
            .post(url)
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .header(CACHE_CONTROL, HeaderValue::from_static("no-store"))
            .timeout(REQUEST_TIMEOUT)
            .form(form)
            .send()
            .await
            .map_err(|e| {
                let reason = transport_reason(&e);
                if single_use && !e.is_connect() {
                    BrainClientError::OutcomeUnknown(reason)
                } else {
                    BrainClientError::Transport(reason)
                }
            })?;
        let status = resp.status().as_u16();
        let bytes = read_bounded(resp, MAX_ISSUER_RESPONSE_BYTES)
            .await
            .map_err(|e| match e {
                BrainClientError::Transport(r) if single_use => BrainClientError::OutcomeUnknown(r),
                e => e,
            })?;
        Ok((status, Zeroizing::new(bytes)))
    }
}

fn tokens_from(bytes: &[u8]) -> BrainResult<IssuerTokens> {
    let body: TokenBody = serde_json::from_slice(bytes)
        .map_err(|_| BrainClientError::Protocol("token: unexpected response".into()))?;
    let access = Zeroizing::new(body.access_token);
    let refresh = body.refresh_token.map(Zeroizing::new);
    if !valid_token(&access) || refresh.as_deref().is_some_and(|r| !valid_token(r)) {
        return Err(BrainClientError::Protocol("token: malformed values".into()));
    }
    Ok(IssuerTokens {
        access_token: access,
        refresh_token: refresh,
    })
}

/// An OAuth error answer as an API error carrying only the closed `error` code.
fn oauth_api_error(status: u16, bytes: &[u8]) -> BrainClientError {
    let code = serde_json::from_slice::<OAuthError>(bytes)
        .ok()
        .map(|e| e.error)
        .filter(|c| c.len() <= 64 && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
    BrainClientError::Api {
        status,
        code: None,
        message: code.unwrap_or_else(|| "sign-in service".into()),
        retry_after_ms: None,
    }
}

#[cfg(test)]
#[path = "../tests/unit/oidc_recovery.rs"]
mod oidc_recovery;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_issuer_must_be_tls_and_plain() {
        assert_eq!(
            validate_issuer("https://auth.example/", false).unwrap(),
            "https://auth.example"
        );
        assert!(validate_issuer("https://auth.example/t/acme", false).is_ok());
        assert!(validate_issuer("http://127.0.0.1:9", false).is_ok());
        assert!(validate_issuer("http://auth.example", false).is_err());
        assert!(validate_issuer("https://u:p@auth.example", false).is_err());
        assert!(validate_issuer("https://auth.example?x=1", false).is_err());
        assert!(validate_issuer("https://auth.example#x", false).is_err());
        assert!(validate_issuer("javascript:alert(1)", false).is_err());
    }

    #[test]
    fn a_stored_token_belongs_to_one_issuer_and_client() {
        let cfg = |iss: &str, cid: &str| OidcClientConfig {
            issuer: iss.into(),
            client_id: Some(cid.into()),
            display_name: None,
            loopback: false,
        };
        let http = reqwest::Client::new();
        let a = IssuerClient::new(http.clone(), &cfg("https://a.example", "desk"), false).unwrap();
        let b = IssuerClient::new(http.clone(), &cfg("https://b.example", "desk"), false).unwrap();
        let c = IssuerClient::new(http, &cfg("https://a.example", "other"), false).unwrap();
        let vault = MemoryVault::default();
        assert!(a.stored_refresh(&vault).is_none());
        a.store_refresh(&vault, "rt-1").unwrap();
        assert_eq!(
            a.stored_refresh(&vault).as_deref().map(String::as_str),
            Some("rt-1")
        );
        assert!(b.stored_refresh(&vault).is_none());
        assert!(c.stored_refresh(&vault).is_none());
        vault.delete(VAULT_KEY).unwrap();
        assert!(a.stored_refresh(&vault).is_none());
    }

    #[test]
    fn discovery_endpoints_must_share_the_constructed_issuers_origin() {
        let client = |iss: &str, insecure: bool| {
            let cfg = OidcClientConfig {
                issuer: iss.into(),
                client_id: Some("desk".into()),
                display_name: None,
                loopback: false,
            };
            IssuerClient::new(reqwest::Client::new(), &cfg, insecure).unwrap()
        };
        // A tenant path and trailing slashes on the configured issuer do not change its origin.
        let c = client(" https://auth.example/t/acme// ", false);
        assert_eq!(c.issuer(), "https://auth.example/t/acme");
        assert_eq!(
            c.same_origin("https://auth.example/token").unwrap(),
            "https://auth.example/token"
        );
        assert!(c.same_origin("https://auth.example:443/device").is_ok());
        // Host case does not change the origin.
        assert!(c.same_origin("https://AUTH.EXAMPLE/token").is_ok());
        for off in [
            "https://auth.example./token",
            "https://evil.example/token",
            "https://auth.example.evil/token",
            "https://auth.example:8443/token",
            "http://auth.example/token",
            "https://u:p@auth.example/token",
            "https://auth.example/token#frag",
            "not a url",
        ] {
            assert!(c.same_origin(off).is_err(), "{off} must be refused");
        }
        // Plain http is only for loopback, unless insecure HTTP is allowed.
        let local = client("http://127.0.0.1:9", false);
        assert!(local.same_origin("http://127.0.0.1:9/token").is_ok());
        assert!(local.same_origin("http://127.0.0.1:10/token").is_err());
        // An internationalised host and its punycode spelling are the same origin.
        let idn = client("https://xn--bcher-kva.example", false);
        assert!(idn.same_origin("https://bücher.example/token").is_ok());
        assert!(idn.same_origin("https://bucher.example/token").is_err());
        let dev = client("http://auth.test", true);
        assert!(dev.same_origin("http://auth.test/token").is_ok());
    }

    #[test]
    fn no_client_id_means_no_client() {
        let cfg = OidcClientConfig {
            issuer: "https://a.example".into(),
            client_id: None,
            display_name: None,
            loopback: false,
        };
        assert!(IssuerClient::new(reqwest::Client::new(), &cfg, false).is_err());
    }

    #[test]
    fn tokens_never_debug_their_values() {
        let t = tokens_from(br#"{"access_token":"ACC3SS","refresh_token":"R3FRESH"}"#).unwrap();
        let shown = format!("{t:?}");
        assert!(!shown.contains("ACC3SS") && !shown.contains("R3FRESH"));
        assert!(tokens_from(br#"{"access_token":"a b"}"#).is_err());
    }
}
