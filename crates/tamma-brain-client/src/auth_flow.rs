//! One-click browser sign-in for Tamma Desktop: the RFC 8628 device authorization flow
//! against the Tamma Desktop identity portal, and silent rotation of the seat value.
//!
//! * [`DeviceAuthClient`] speaks the portal's four endpoints (`/api/v1/device/start`,
//!   `/api/v1/device/poll`, `/api/v1/token/refresh`, `/api/v1/token/revoke`) over the shared
//!   pooled rustls client: no redirects, bounded responses, `cache-control: no-store`.
//! * When the portal names an OpenID Connect sign-in service (`/api/v1/sign-in/config`), the
//!   device code flow runs at that service instead ([`crate::oidc`]), and its access token is
//!   traded once for a seat (`/api/v1/device/oidc/exchange`). The service's refresh token is
//!   kept only in the OS keychain.
//! * The `device_code`, seat value and refresh value live only in `Zeroizing` buffers inside
//!   this process and in the OS keychain. Nothing here returns them: the sign-in view
//!   ([`LoginView`]) carries the user code and verification link only.
//! * [`SeatAuth`] is the managed bearer used for every Brain request: it refreshes the seat
//!   value shortly before expiry (and once after a `401`), persisting the rotated refresh
//!   value atomically. Refreshes are serialized so a single-use refresh value is never
//!   presented twice.
//!
//! Mode invariant: starting a sign-in is an explicit user action against the identity portal;
//! it never contacts `tamma-brain` unless Tamma AI is ON (for the automatic device
//! registration that follows an approval).

use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use reqwest::header::{HeaderValue, CACHE_CONTROL, CONTENT_TYPE};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use zeroize::{Zeroize as _, Zeroizing};

use crate::client::{
    api_error, is_loopback, read_bounded, transport_reason, validate_brain_url, RemoteWorkflowBrain,
};
use crate::device::{
    now_ms, sanitize_email, unverified_seat_email, unverified_seat_tier, DeviceIdentity,
    SeatSession, SessionStore, MAX_BEARER_CHARS,
};
use crate::error::{BrainClientError, BrainResult};
use crate::oidc::{IssuerClient, IssuerEndpoints, IssuerPoll, IssuerVault, RefreshFailure};
use crate::protocol::{SeatTier, DEVICE_KEY_HEADER, DPOP_HEADER};
use crate::seat_vault::SeatVault;
use crate::store::BrainStore;

/// Shared, rotatable handle to the installation's Ed25519 device identity. It is loaded from
/// the keychain on first use (Free mode never reads it), and a load that failed (a
/// locked keychain) is tried again next time.
#[derive(Debug, Clone)]
pub(crate) struct DeviceSlot {
    dir: PathBuf,
    vault: Arc<dyn SeatVault>,
    current: Arc<RwLock<Option<Arc<DeviceIdentity>>>>,
    rotate_lock: Arc<Mutex<()>>,
    /// Another computer's device (`TAMMA_BORROWED_SEAT=1`): never rotated.
    borrowed: bool,
}

impl DeviceSlot {
    pub(crate) fn new(dir: PathBuf, vault: Arc<dyn SeatVault>) -> Self {
        DeviceSlot {
            dir,
            vault,
            current: Arc::new(RwLock::new(None)),
            rotate_lock: Arc::new(Mutex::new(())),
            borrowed: false,
        }
    }

    /// A slot that already holds `identity` (tests).
    #[cfg(test)]
    pub(crate) fn with_identity(
        dir: PathBuf,
        vault: Arc<dyn SeatVault>,
        identity: Arc<DeviceIdentity>,
    ) -> Self {
        let slot = Self::new(dir, vault);
        *slot.current.write().unwrap_or_else(|e| e.into_inner()) = Some(identity);
        slot
    }

    /// Marks the device as another computer's: [`Self::rotate`] then refuses.
    pub(crate) fn borrowed(mut self, borrowed: bool) -> Self {
        self.borrowed = borrowed;
        self
    }

    fn loaded(&self) -> Option<Arc<DeviceIdentity>> {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The identity, loaded (or made) on first use. A locked or unavailable keychain is
    /// [`BrainClientError::KeychainUnavailable`].
    pub(crate) fn current(&self) -> BrainResult<Arc<DeviceIdentity>> {
        if let Some(identity) = self.loaded() {
            return Ok(identity);
        }
        let _guard = self
            .rotate_lock
            .lock()
            .map_err(|_| BrainClientError::Local("device rotation lock poisoned".into()))?;
        if let Some(identity) = self.loaded() {
            return Ok(identity);
        }
        let identity = Arc::new(DeviceIdentity::load_or_create(&self.dir, &*self.vault)?);
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = Some(identity.clone());
        Ok(identity)
    }

    /// `(device_id, thumbprint)` without reading the keychain: the loaded identity's, else
    /// the public `device.json`'s. `None` before the first identity is made.
    pub(crate) fn public(&self) -> Option<(String, String)> {
        match self.loaded() {
            Some(d) => Some((d.device_id().to_owned(), d.thumbprint())),
            None => DeviceIdentity::public_in(&self.dir),
        }
    }

    /// Archives the previous public `device.json`, replaces the private seed in the keychain
    /// and swaps in a fresh identity.
    pub(crate) fn rotate(&self) -> BrainResult<Arc<DeviceIdentity>> {
        if self.borrowed {
            return Err(BrainClientError::BorrowedSeat);
        }
        let _guard = self
            .rotate_lock
            .lock()
            .map_err(|_| BrainClientError::Local("device rotation lock poisoned".into()))?;
        let next = Arc::new(DeviceIdentity::rotate(&self.dir, &*self.vault)?);
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = Some(next.clone());
        Ok(next)
    }
}

/// Sanitizes a denial reason token from the identity portal (ASCII lowercase, bounded).
pub(crate) fn sanitize_reason(raw: Option<String>) -> Option<String> {
    let raw = raw?;
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .take(64)
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_ascii_lowercase())
    }
}

/// Whether a denial reason indicates the stored device identity was tombstoned or collided
/// server-side and should be rotated once.
pub(crate) fn is_rotatable_denial_reason(reason: Option<&str>) -> bool {
    matches!(reason, Some("device_revoked") | Some("device_key_conflict"))
}

/// Detects a server API error whose payload indicates this device identity was revoked or
/// conflicted with an existing key.
pub(crate) fn rotatable_reason_from_error(err: &BrainClientError) -> Option<&'static str> {
    match err {
        BrainClientError::Api { message, .. } => {
            let lower = message.to_ascii_lowercase();
            if lower.contains("device_revoked") || lower.contains("device has been revoked") {
                Some("device_revoked")
            } else if lower.contains("device_key_conflict") {
                Some("device_key_conflict")
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Default Tamma Desktop identity portal origin.
pub const DEFAULT_AUTH_URL: &str = "https://desktop.tamma.dev";
/// Environment variable overriding the identity portal origin.
pub const AUTH_URL_ENV: &str = "TAMMA_AUTH_URL";

/// Identity portal routes (Wave 16A wire contract).
pub mod auth_paths {
    pub const DEVICE_START: &str = "/api/v1/device/start";
    pub const DEVICE_POLL: &str = "/api/v1/device/poll";
    pub const TOKEN_REFRESH: &str = "/api/v1/token/refresh";
    pub const TOKEN_REVOKE: &str = "/api/v1/token/revoke";
    /// Whether an OpenID Connect sign-in service is on, and which (see [`crate::oidc`]).
    pub const SIGN_IN_CONFIG: &str = "/api/v1/sign-in/config";
    /// Trades the sign-in service's access token for a seat.
    pub const OIDC_EXCHANGE: &str = "/api/v1/device/oidc/exchange";
    /// Owner-made test seat: one-time enrollment code + device key proof (no browser).
    pub const TEST_SEAT_ENROLL: &str = "/api/v1/test-seats/enroll";
}

/// Prefix of a test-seat enrollment code.
pub const ENROLLMENT_CODE_PREFIX: &str = "tse_";

/// Whether `v` has the shape of a test-seat enrollment code (`tse_` + 43 base64url chars).
pub fn is_enrollment_code(v: &str) -> bool {
    v.len() == ENROLLMENT_CODE_PREFIX.len() + 43
        && v.starts_with(ENROLLMENT_CODE_PREFIX)
        && v[ENROLLMENT_CODE_PREFIX.len()..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Largest response body accepted from the identity portal.
const MAX_AUTH_RESPONSE_BYTES: usize = 64 * 1024;
/// Longest accepted sign-in lifetime (`expires_in`, seconds).
const MAX_LOGIN_SECS: u64 = 3600;
/// Longest accepted poll interval (seconds).
const MAX_INTERVAL_SECS: u64 = 60;
/// Consecutive transient poll failures tolerated before the sign-in fails.
const MAX_POLL_FAILURES: u32 = 10;
/// Query keys that must never appear in a verification link.
const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "device_code",
    "token",
    "secret",
    "password",
    "passwd",
    "jwt",
    "session",
    "credential",
    "api_key",
    "apikey",
    "assertion",
    "verifier",
];

// ── wire DTOs ───────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
struct DeviceStartRequest<'a> {
    device_id: &'a str,
    key_thumbprint: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'a str>,
}

/// `POST /api/v1/device/start` response. `device_code` is wiped on drop and never shown.
#[derive(Deserialize)]
pub struct DeviceStartResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub expires_in: u64,
    pub interval: u64,
}

impl std::fmt::Debug for DeviceStartResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceStartResponse")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

impl Drop for DeviceStartResponse {
    fn drop(&mut self) {
        self.device_code.zeroize();
    }
}

#[derive(Serialize)]
struct PollRequest<'a> {
    device_code: &'a str,
    device_id: &'a str,
    key_thumbprint: &'a str,
}

#[derive(Serialize)]
struct ExchangeRequest<'a> {
    access_token: &'a str,
    device_id: &'a str,
    key_thumbprint: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'a str>,
}

/// `POST /api/v1/device/poll` (and `/api/v1/device/oidc/exchange`) response.
#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PollResponse {
    Pending,
    SlowDown {
        #[serde(default)]
        interval: Option<u64>,
    },
    Denied {
        #[serde(default)]
        reason: Option<String>,
    },
    Expired,
    Approved(ApprovedSeat),
}

/// The approved sign-in. Secret fields are wiped on drop and never shown.
#[derive(Deserialize)]
pub struct ApprovedSeat {
    pub seat_jwt: String,
    pub refresh_token: String,
    pub expires_at_ms: u64,
    pub seat_tier: SeatTier,
    pub tamma_ai_enabled: bool,
    #[serde(default)]
    pub brain_url: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}

impl std::fmt::Debug for ApprovedSeat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovedSeat")
            .field("expires_at_ms", &self.expires_at_ms)
            .field("seat_tier", &self.seat_tier)
            .field("tamma_ai_enabled", &self.tamma_ai_enabled)
            .field("brain_url", &self.brain_url)
            .finish_non_exhaustive()
    }
}

impl Drop for ApprovedSeat {
    fn drop(&mut self) {
        self.seat_jwt.zeroize();
        self.refresh_token.zeroize();
    }
}

#[derive(Serialize)]
struct EnrollRequest<'a> {
    enrollment_code: &'a str,
    device_id: &'a str,
    key_thumbprint: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'a str>,
}

#[derive(Serialize)]
struct RefreshRequest<'a> {
    refresh_token: &'a str,
    device_id: &'a str,
    key_thumbprint: &'a str,
}

/// `POST /api/v1/token/refresh` response. Secret fields are wiped on drop and never shown.
#[derive(Deserialize)]
pub struct RefreshedSeat {
    pub seat_jwt: String,
    pub refresh_token: String,
    pub expires_at_ms: u64,
    pub seat_tier: SeatTier,
    pub tamma_ai_enabled: bool,
    #[serde(default)]
    pub email: Option<String>,
}

impl std::fmt::Debug for RefreshedSeat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshedSeat")
            .field("expires_at_ms", &self.expires_at_ms)
            .field("seat_tier", &self.seat_tier)
            .field("tamma_ai_enabled", &self.tamma_ai_enabled)
            .finish_non_exhaustive()
    }
}

impl Drop for RefreshedSeat {
    fn drop(&mut self) {
        self.seat_jwt.zeroize();
        self.refresh_token.zeroize();
    }
}

#[derive(Debug, Deserialize)]
struct RevokeResponse {
    revoked: bool,
}

// ── validation ──────────────────────────────────────────────────────────────────────────────

/// Validates and normalizes an identity portal origin (same rules as the Brain URL: `https://`,
/// or plain `http://` for loopback only; no path, query, fragment or credentials).
pub fn validate_auth_url(raw: &str, allow_insecure_http: bool) -> BrainResult<String> {
    validate_brain_url(raw, allow_insecure_http)
}

/// Validates a verification link from the portal: `https://` (or loopback `http://`), no
/// credentials or fragment, no sensitive query keys, and never carrying the `device_code`.
pub fn validate_verification_uri(
    raw: &str,
    allow_insecure_http: bool,
    device_code: &str,
) -> BrainResult<String> {
    let bad = |why: &str| BrainClientError::InvalidUrl(format!("verification link {why}"));
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 2048 {
        return Err(bad("must be 1-2048 characters"));
    }
    if !device_code.is_empty() && raw.contains(device_code) {
        return Err(bad("must not carry the device code"));
    }
    let url = reqwest::Url::parse(raw).map_err(|_| bad("is not a URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("must not embed credentials"));
    }
    if url.fragment().is_some() {
        return Err(bad("must not carry a fragment"));
    }
    let host = url.host_str().ok_or_else(|| bad("must name a host"))?;
    match url.scheme() {
        "https" => {}
        "http" if is_loopback(host) || allow_insecure_http => {}
        _ => return Err(bad("must use https://")),
    }
    for (k, _) in url.query_pairs() {
        let k = k.to_ascii_lowercase();
        if SENSITIVE_QUERY_KEYS.iter().any(|s| k.contains(s)) {
            return Err(bad("must not carry sensitive query parameters"));
        }
    }
    Ok(url.to_string())
}

fn valid_user_code(c: &str) -> bool {
    !c.is_empty()
        && c.len() <= 32
        && c.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b' '))
}

pub(crate) fn valid_opaque(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= MAX_BEARER_CHARS
        && !v.chars().any(|c| c.is_whitespace() || c.is_control())
}

// ── portal client ───────────────────────────────────────────────────────────────────────────

/// Client for the Tamma Desktop identity portal (pooled rustls client, no redirects).
#[derive(Clone)]
pub struct DeviceAuthClient {
    http: reqwest::Client,
    base_url: String,
}

impl std::fmt::Debug for DeviceAuthClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceAuthClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl DeviceAuthClient {
    /// `base_url` must already be validated with [`validate_auth_url`].
    pub fn new(http: reqwest::Client, base_url: String) -> Self {
        DeviceAuthClient { http, base_url }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// `POST /api/v1/device/start` for this installation's device key.
    pub async fn start(
        &self,
        device: &DeviceIdentity,
        label: Option<&str>,
    ) -> BrainResult<DeviceStartResponse> {
        let thumb = device.thumbprint();
        let req = DeviceStartRequest {
            device_id: device.device_id(),
            key_thumbprint: &thumb,
            label,
        };
        self.post(auth_paths::DEVICE_START, &req).await
    }

    /// `POST /api/v1/device/poll`.
    pub async fn poll(
        &self,
        device_code: &str,
        device: &DeviceIdentity,
    ) -> BrainResult<PollResponse> {
        let thumb = device.thumbprint();
        let req = PollRequest {
            device_code,
            device_id: device.device_id(),
            key_thumbprint: &thumb,
        };
        self.post(auth_paths::DEVICE_POLL, &req).await
    }

    /// `POST /api/v1/token/refresh` (the presented refresh value is single-use).
    pub async fn refresh(
        &self,
        current: &str,
        device: &DeviceIdentity,
    ) -> BrainResult<RefreshedSeat> {
        let thumb = device.thumbprint();
        let req = RefreshRequest {
            refresh_token: current,
            device_id: device.device_id(),
            key_thumbprint: &thumb,
        };
        // Proof that this device holds its key, bound to the refresh value. A test seat's
        // refresh requires it; the portal ignores it for everyone else.
        let proof = KeyProof::new(device, auth_paths::TOKEN_REFRESH, current)?;
        self.send(auth_paths::TOKEN_REFRESH, &req, true, Some(&proof))
            .await
    }

    /// `POST /api/v1/test-seats/enroll`: signs an owner-made test seat in on this device with
    /// a one-time enrollment code, proving possession of the device key the seat is bound to.
    /// The code is single use, so a failure after sending is `OutcomeUnknown`.
    pub async fn enroll_test_seat(
        &self,
        enrollment_code: &str,
        device: &DeviceIdentity,
        label: Option<&str>,
    ) -> BrainResult<ApprovedSeat> {
        let thumb = device.thumbprint();
        let req = EnrollRequest {
            enrollment_code,
            device_id: device.device_id(),
            key_thumbprint: &thumb,
            label,
        };
        let proof = KeyProof::new(device, auth_paths::TEST_SEAT_ENROLL, enrollment_code)?;
        self.send(auth_paths::TEST_SEAT_ENROLL, &req, true, Some(&proof))
            .await
    }

    /// `POST /api/v1/token/revoke`.
    pub async fn revoke(&self, current: &str, device: &DeviceIdentity) -> BrainResult<bool> {
        let thumb = device.thumbprint();
        let req = RefreshRequest {
            refresh_token: current,
            device_id: device.device_id(),
            key_thumbprint: &thumb,
        };
        let r: RevokeResponse = self.post(auth_paths::TOKEN_REVOKE, &req).await?;
        Ok(r.revoked)
    }

    /// `GET /api/v1/sign-in/config`. A portal without the route (`404`) has no sign-in service.
    pub async fn sign_in_config(&self) -> BrainResult<crate::oidc::SignInConfig> {
        let path = auth_paths::SIGN_IN_CONFIG;
        let resp = self
            .http
            .get(format!("{}{}", self.base_url, path))
            .header(CACHE_CONTROL, HeaderValue::from_static("no-store"))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| BrainClientError::Transport(transport_reason(&e)))?;
        let status = resp.status();
        let bytes = read_bounded(resp, MAX_AUTH_RESPONSE_BYTES).await?;
        if status.as_u16() == 404 {
            return Ok(crate::oidc::SignInConfig::default());
        }
        if !status.is_success() {
            return Err(api_error(status.as_u16(), &bytes));
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| BrainClientError::Protocol(format!("{path}: unexpected response")))
    }

    /// `POST /api/v1/device/oidc/exchange`: the sign-in service's access token for a seat
    /// bound to this device. The portal uses each access token once.
    pub async fn exchange(
        &self,
        access_token: &str,
        device: &DeviceIdentity,
        label: Option<&str>,
    ) -> BrainResult<PollResponse> {
        let thumb = device.thumbprint();
        let req = ExchangeRequest {
            access_token,
            device_id: device.device_id(),
            key_thumbprint: &thumb,
            label,
        };
        self.send(auth_paths::OIDC_EXCHANGE, &req, true, None).await
    }

    async fn post<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        path: &'static str,
        body: &Req,
    ) -> BrainResult<Resp> {
        self.send(path, body, false, None).await
    }

    /// With `single_use`, for a request that uses up what it carries (a refresh value): only a
    /// failure to connect, when nothing was sent, is `Transport`. A failure after sending (a
    /// timeout waiting for the answer, a dropped connection, an unreadable body) is
    /// `OutcomeUnknown`, since the portal may have acted on it.
    async fn send<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        path: &'static str,
        body: &Req,
        single_use: bool,
        proof: Option<&KeyProof>,
    ) -> BrainResult<Resp> {
        let lost = |e: BrainClientError| match e {
            BrainClientError::Transport(r) if single_use => BrainClientError::OutcomeUnknown(r),
            e => e,
        };
        let payload = Zeroizing::new(
            serde_json::to_vec(body).map_err(|e| BrainClientError::Invalid(e.to_string()))?,
        );
        let mut request = self
            .http
            .post(format!("{}{}", self.base_url, path))
            .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
            .header(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Some(p) = proof {
            request = request
                .header(DEVICE_KEY_HEADER, p.public_key.as_str())
                .header(DPOP_HEADER, p.proof.as_str());
        }
        let resp = request.body(payload.to_vec()).send().await.map_err(|e| {
            let err = BrainClientError::Transport(transport_reason(&e));
            if e.is_connect() {
                err
            } else {
                lost(err)
            }
        })?;
        let status = resp.status();
        let bytes = Zeroizing::new(
            read_bounded(resp, MAX_AUTH_RESPONSE_BYTES)
                .await
                .map_err(lost)?,
        );
        if status.is_success() {
            // Never echo the decoder's message: it can quote response content.
            return serde_json::from_slice(&bytes)
                .map_err(|_| BrainClientError::Protocol(format!("{path}: unexpected response")));
        }
        Err(api_error(status.as_u16(), &bytes))
    }
}

/// A proof, signed by the device key, that binds one request to the secret it carries
/// (`ath = b64url(sha256(secret))`), with the raw public key beside it: the identity portal
/// keeps only the key's thumbprint.
struct KeyProof {
    public_key: String,
    proof: Zeroizing<String>,
}

impl KeyProof {
    fn new(device: &DeviceIdentity, path: &str, secret: &str) -> BrainResult<Self> {
        Ok(KeyProof {
            public_key: device.public_key_b64(),
            proof: Zeroizing::new(device.sign_dpop("POST", path, secret, now_ms(), None)?),
        })
    }
}

// ── managed seat (silent refresh) ───────────────────────────────────────────────────────────

/// Whether a failed refresh provably left its value unused: nothing was sent (a failure to
/// connect), or the portal was too busy to look at it (`429`). Anything else, any other `4xx`
/// included (a `408`, or a refusal after the portal used the value up), may have used it up,
/// and a refused value is of no further use either.
pub(crate) fn nothing_used_up(e: &BrainClientError) -> bool {
    matches!(e, BrainClientError::Transport(_)) || matches!(e.http_status(), Some(429))
}

/// What a background refresh did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefreshAhead {
    Refreshed,
    /// Not within a minute of expiry (another refresh got there first).
    NotDue,
    /// No refresh value, or one bound to another identity portal.
    NotRefreshable,
    /// Tamma AI is off.
    Disabled,
}

/// The stored seat session used as a Brain bearer, refreshed silently.
pub struct SeatAuth {
    session: SessionStore,
    brain_origin: String,
    auth: Option<DeviceAuthClient>,
    device: DeviceSlot,
    store: Arc<BrainStore>,
    refresh_lock: Arc<tokio::sync::Mutex<()>>,
    /// Runs each refresh's network-and-save step to the end, even if its caller is dropped.
    tasks: tokio_util::task::TaskTracker,
}

impl std::fmt::Debug for SeatAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeatAuth")
            .field("brain_origin", &self.brain_origin)
            .field("auth", &self.auth)
            .finish_non_exhaustive()
    }
}

impl SeatAuth {
    pub(crate) fn new(
        session: SessionStore,
        brain_origin: String,
        auth: Option<DeviceAuthClient>,
        device: DeviceSlot,
        store: Arc<BrainStore>,
        refresh_lock: Arc<tokio::sync::Mutex<()>>,
        tasks: tokio_util::task::TaskTracker,
    ) -> Self {
        SeatAuth {
            session,
            brain_origin,
            auth,
            device,
            store,
            refresh_lock,
            tasks,
        }
    }

    async fn lock(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.refresh_lock.clone().lock_owned().await
    }

    fn load(&self) -> BrainResult<SeatSession> {
        self.session
            .load_session(
                &self.brain_origin,
                self.auth.as_ref().map(DeviceAuthClient::base_url),
            )?
            .ok_or(BrainClientError::NotSignedIn)
    }

    fn can_refresh(&self, s: &SeatSession) -> bool {
        s.refresh_token.is_some()
            && matches!((&self.auth, &s.auth_origin), (Some(a), Some(bound)) if a.base_url() == bound)
    }

    /// The current seat value, refreshed first when it expires within a minute. A failed
    /// refresh falls back to the current value while it is still valid.
    /// A request asks for one seat: if, while it waited for another refresh, the stored session
    /// became another seat, it fails (`Cancelled`) instead of going out as that seat.
    pub async fn bearer(&self) -> BrainResult<Zeroizing<String>> {
        let s = self.load()?;
        if !s.needs_refresh(now_ms()) || !self.can_refresh(&s) {
            return Ok(s.seat_jwt);
        }
        let expected = crate::github_app::seat_key(&s.brain_origin, &s.seat_jwt);
        let guard = self.lock().await;
        // Another request may have rotated it while we waited.
        let s = self.load()?;
        if crate::github_app::seat_key(&s.brain_origin, &s.seat_jwt) != expected {
            return Err(BrainClientError::Cancelled);
        }
        if !s.needs_refresh(now_ms()) || !self.can_refresh(&s) {
            return Ok(s.seat_jwt);
        }
        match self.refresh(&s, guard).await {
            Ok(fresh) => Ok(fresh),
            // Refreshed into another seat: this request belonged to the old one.
            Err(BrainClientError::Cancelled) => Err(BrainClientError::Cancelled),
            Err(e) if s.expired(now_ms()) => Err(e),
            Err(e) => {
                tracing::debug!(code = %e.stable_code(), "seat refresh failed; using current value");
                Ok(s.seat_jwt)
            }
        }
    }

    /// Background refresh ([`crate::seat_refresh`]): the same refresh as [`Self::bearer`],
    /// under the same lock, so a refresh value is never presented by both. Refreshes only
    /// when the stored seat is due ([`SeatSession::needs_refresh`]), re-checked under the lock.
    pub(crate) async fn refresh_ahead(&self) -> BrainResult<RefreshAhead> {
        let guard = self.lock().await;
        if !self.store.settings()?.tamma_ai_enabled || !self.store.workflow_consent()? {
            return Ok(RefreshAhead::Disabled);
        }
        let s = self.load()?;
        if !self.can_refresh(&s) {
            return Ok(RefreshAhead::NotRefreshable);
        }
        if !s.needs_refresh(now_ms()) {
            return Ok(RefreshAhead::NotDue);
        }
        match self.refresh(&s, guard).await {
            // `Cancelled`: refreshed into another seat; the new session is stored all the same.
            Ok(_) | Err(BrainClientError::Cancelled) => Ok(RefreshAhead::Refreshed),
            Err(e) => Err(e),
        }
    }

    /// After the Brain rejected `rejected` with `401`: the newer stored value if another
    /// request already rotated it, otherwise a refreshed one (`None` when not refreshable).
    pub async fn after_unauthorized(
        &self,
        rejected: &str,
    ) -> BrainResult<Option<Zeroizing<String>>> {
        let guard = self.lock().await;
        let s = self.load()?;
        if s.seat_jwt.as_str() != rejected {
            // Rotated meanwhile; if into another seat, this request doesn't go out as it.
            if crate::github_app::seat_key(&s.brain_origin, rejected)
                != crate::github_app::seat_key(&s.brain_origin, &s.seat_jwt)
            {
                return Err(BrainClientError::Cancelled);
            }
            return Ok(Some(s.seat_jwt));
        }
        if !self.can_refresh(&s) {
            return Ok(None);
        }
        self.refresh(&s, guard).await.map(Some)
    }

    /// Rotates the session (`guard` is the caller's hold on `refresh_lock`).
    ///
    /// A refresh value is single-use, so it is sent at most once: while it is out, the stored
    /// session keeps no refresh value (a crash or a lost answer then leaves nothing to send
    /// again). It is put back only when the failure provably used nothing up
    /// ([`nothing_used_up`]: a failure to connect, or `429`). After any other failure the seat
    /// is kept until it expires, without a refresh value: the person signs in again then. Every
    /// write is skipped if the session changed while the refresh was out (sign-out, another
    /// seat).
    ///
    /// The network-and-save step runs as its own task, holding the lock, so a caller that is
    /// dropped meanwhile (a cancelled run, a woken poll) can't lose the rotated value. It is
    /// bounded by the HTTP timeout.
    async fn refresh(
        &self,
        s: &SeatSession,
        guard: tokio::sync::OwnedMutexGuard<()>,
    ) -> BrainResult<Zeroizing<String>> {
        let (Some(auth), Some(current)) = (&self.auth, &s.refresh_token) else {
            return Err(BrainClientError::NotSignedIn);
        };
        let gen = self.session.generation();
        // Written without the lock (`brain.auth.*`, `brain.configure`) since the caller loaded?
        let unchanged = self
            .load()
            .ok()
            .is_some_and(|now| now.refresh_token.as_ref() == Some(current));
        if !unchanged {
            return Err(BrainClientError::Cancelled);
        }
        // The device key first: a locked keychain must fail before the refresh value is taken
        // off the stored session, or the unused value would be lost.
        let identity = self.device.current()?;
        let Some(out_gen) = self.session.save_session_if(gen, &s.without_refresh())? else {
            return Err(BrainClientError::Cancelled);
        };
        let flight = Flight {
            out: self.session.refresh_out(out_gen),
            _guard: guard,
            auth: auth.clone(),
            current: current.clone(),
            s: s.duplicate(),
            out_gen,
            session: self.session.clone(),
            store: self.store.clone(),
            identity,
            device: self.device.clone(),
        };
        self.tasks
            .spawn(flight.run())
            .await
            .unwrap_or_else(stopped_refresh)
    }
}

fn stopped_refresh(_: tokio::task::JoinError) -> BrainResult<Zeroizing<String>> {
    Err(BrainClientError::Local("seat refresh stopped".into()))
}

/// One refresh in flight: the request and what it stores, owned so it can finish on its own.
struct Flight {
    out: crate::device::RefreshOut,
    _guard: tokio::sync::OwnedMutexGuard<()>,
    auth: DeviceAuthClient,
    current: Zeroizing<String>,
    s: SeatSession,
    out_gen: u64,
    session: SessionStore,
    store: Arc<BrainStore>,
    /// The device key the refresh is proven with (read before the flight started).
    identity: Arc<DeviceIdentity>,
    device: DeviceSlot,
}

impl Flight {
    async fn run(self) -> BrainResult<Zeroizing<String>> {
        let s = &self.s;
        let out_gen = self.out_gen;
        let device = self.identity.clone();
        let mut r = match self.auth.refresh(&self.current, &device).await {
            Ok(r) => r,
            Err(e) if nothing_used_up(&e) => {
                self.session.save_session_if(out_gen, s)?;
                return Err(e);
            }
            Err(e) => {
                // The device was revoked: rotate it, unless the session changed meanwhile (a
                // new sign-in keeps its device).
                if rotatable_reason_from_error(&e).is_some() && self.session.generation() == out_gen
                {
                    if let Ok(next_device) = self.device.rotate() {
                        let _ = self.session.clear_if(out_gen);
                        let _ = self.store.set_device_registered(false);
                        // GitHub updates of this seat stop.
                        let _ = self.store.gh_reset();
                        tracing::info!(
                            old_device_id = %device.device_id(),
                            new_device_id = %next_device.device_id(),
                            "device identity rotated after refresh reported device revocation"
                        );
                    }
                } else {
                    tracing::warn!(
                        code = %e.stable_code(),
                        "seat refresh failed; its refresh value won't be sent again"
                    );
                }
                return Err(e);
            }
        };
        let seat = Zeroizing::new(std::mem::take(&mut r.seat_jwt));
        let next_refresh = Zeroizing::new(std::mem::take(&mut r.refresh_token));
        if !valid_opaque(&seat) || !valid_opaque(&next_refresh) {
            // The portal answered `200`: the presented value is used up.
            return Err(BrainClientError::Protocol(
                "token/refresh: malformed sign-in values".into(),
            ));
        }
        let email = r
            .email
            .as_deref()
            .and_then(sanitize_email)
            .or_else(|| unverified_seat_email(&seat))
            .or_else(|| s.email.clone());
        let next = SeatSession {
            brain_origin: s.brain_origin.clone(),
            auth_origin: s.auth_origin.clone(),
            seat_jwt: seat,
            refresh_token: Some(next_refresh),
            expires_at_ms: Some(r.expires_at_ms),
            seat_tier: Some(r.seat_tier),
            tamma_ai_enabled: Some(r.tamma_ai_enabled),
            email,
        };
        // The new value is stored first, so a later local failure can't lose it.
        if self.session.save_session_if(out_gen, &next)?.is_none() {
            tracing::info!("session changed during a seat refresh; the refreshed seat is dropped");
            return Err(BrainClientError::Cancelled);
        }
        drop(self.out);
        let changed = crate::github_app::seat_changed(Some(s), &s.brain_origin, &next.seat_jwt);
        if changed {
            // The refreshed value is another seat: the old seat's GitHub state is forgotten
            // (it is stored under the old seat's key, so the new seat never reads it).
            self.store.gh_reset()?;
        }
        // The tier the edge router reads from the seat value picks the engine (a move between
        // free and paid voids the ordinary registration, see `BrainStore::set_seat_tier`).
        self.store
            .set_seat_tier(unverified_seat_tier(&next.seat_jwt).unwrap_or(r.seat_tier))?;
        tracing::info!(seat_tier = r.seat_tier.as_str(), "tamma ai seat refreshed");
        if changed {
            // The request that asked for this refresh was made for the old seat (an events
            // request carries its cursor): it fails instead of being sent again as the new one.
            return Err(BrainClientError::Cancelled);
        }
        Ok(next.seat_jwt.clone())
    }
}

// ── browser sign-in state ───────────────────────────────────────────────────────────────────

/// Sign-in lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginStatus {
    Pending,
    Completed,
    Denied,
    Expired,
    Failed,
    Cancelled,
}

/// The non-secret view of a sign-in, as returned over IPC. There is deliberately no field
/// for the `device_code`, seat value or refresh value.
#[derive(Debug, Clone, Serialize)]
pub struct LoginView {
    pub login_id: String,
    pub status: LoginStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_uri_complete: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seat_tier: Option<SeatTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tamma_ai_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_registered: Option<bool>,
}

#[derive(Debug)]
pub(crate) struct LoginEntry {
    pub view: LoginView,
    pub cancel: CancellationToken,
}

/// The single active (or most recent) sign-in.
pub(crate) type LoginSlot = Arc<Mutex<Option<LoginEntry>>>;

/// Result of a completed sign-in.
#[derive(Debug)]
struct Completed {
    seat_tier: SeatTier,
    tamma_ai_enabled: bool,
    device_registered: bool,
    email: Option<String>,
    detail: Option<String>,
}

#[derive(Debug)]
enum Outcome {
    Completed(Completed),
    Denied(Option<String>),
    Expired,
    Cancelled,
    Failed(String),
}

/// Everything the background poller needs (owned, so it can outlive the IPC call).
pub(crate) struct LoginFlow {
    pub auth: DeviceAuthClient,
    pub http: reqwest::Client,
    pub device: DeviceSlot,
    pub store: Arc<BrainStore>,
    pub session: SessionStore,
    pub refresh_lock: Arc<tokio::sync::Mutex<()>>,
    pub brain_origin: String,
    /// Whether an approved `brain_url` may replace the configured Brain origin (only when the
    /// origin is not pinned by `TAMMA_BRAIN_URL`).
    pub adopt_brain_url: bool,
    pub allow_insecure_http: bool,
    pub label: Option<String>,
    pub poll_unit: Duration,
    pub slot: LoginSlot,
    pub login_id: String,
    pub cancel: CancellationToken,
    /// Whether `login_start` already rotated and retried once before polling began.
    pub initial_retried: bool,
    /// Cancels live remote runs (used when the Brain origin changes).
    pub cancel_runs: Arc<dyn Fn() + Send + Sync>,
    /// Woken when the sign-in stores a new session (the background refresher re-plans).
    pub seat_changed: Arc<tokio::sync::Notify>,
    /// Set when the sign-in happens at an OpenID Connect sign-in service ([`Self::run_issuer`]).
    pub issuer: Option<IssuerLogin>,
}

/// A sign-in at the OpenID Connect sign-in service the portal named.
pub(crate) struct IssuerLogin {
    pub client: IssuerClient,
    pub vault: Arc<dyn IssuerVault>,
}

/// Where an issuer sign-in begins.
pub(crate) enum IssuerStart {
    /// Use the refresh token in the vault; on refusal, fall back to the device code flow.
    Silent,
    /// A device code flow already started by `login_start`.
    Device {
        endpoints: IssuerEndpoints,
        device_code: Zeroizing<String>,
        interval: u64,
        deadline_ms: u64,
    },
}

impl std::fmt::Debug for LoginFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginFlow")
            .field("login_id", &self.login_id)
            .field("auth", &self.auth)
            .finish_non_exhaustive()
    }
}

/// Whether `uri` is on the same origin as `base` (the portal, or the sign-in service).
fn require_origin(uri: &str, base: &str) -> BrainResult<()> {
    let same = match (reqwest::Url::parse(uri), reqwest::Url::parse(base)) {
        (Ok(u), Ok(b)) => u.origin() == b.origin(),
        _ => false,
    };
    if same {
        Ok(())
    } else {
        Err(BrainClientError::InvalidUrl(
            "verification link must be on the sign-in origin".into(),
        ))
    }
}

/// Denial reason when the sign-in's email already belongs to another Tamma account (the
/// person signs in to that account and links this method there; accounts are never merged).
pub const EMAIL_IN_USE: &str = "email_in_use";

fn is_email_in_use(e: &BrainClientError) -> bool {
    matches!(e, BrainClientError::Api { status: 409, message, .. } if message == EMAIL_IN_USE)
}

/// Deletes the sign-in service's refresh token (a refusal that a silent retry can't fix).
fn forget_issuer_token(iss: &IssuerLogin) {
    if let Err(e) = iss.vault.delete(crate::oidc::VAULT_KEY) {
        tracing::warn!(code = %e.stable_code(), "sign-in service vault delete failed");
    }
}

/// Validates the start response and returns `(device_code, view)`. Both verification links
/// must be on `origin` (the portal that started the sign-in, or the sign-in service).
pub(crate) fn accept_start(
    mut started: DeviceStartResponse,
    allow_insecure_http: bool,
    login_id: String,
    origin: &str,
) -> BrainResult<(Zeroizing<String>, LoginView, u64, u64)> {
    let device_code = Zeroizing::new(std::mem::take(&mut started.device_code));
    if !valid_opaque(&device_code) {
        return Err(BrainClientError::Protocol(
            "device/start: malformed device code".into(),
        ));
    }
    let user_code = started.user_code.trim().to_owned();
    if !valid_user_code(&user_code) {
        return Err(BrainClientError::Protocol(
            "device/start: malformed user code".into(),
        ));
    }
    let uri =
        validate_verification_uri(&started.verification_uri, allow_insecure_http, &device_code)?;
    let complete = validate_verification_uri(
        &started.verification_uri_complete,
        allow_insecure_http,
        &device_code,
    )?;
    require_origin(&uri, origin)?;
    require_origin(&complete, origin)?;
    let expires_in = started.expires_in.clamp(1, MAX_LOGIN_SECS);
    let expires_at_ms = now_ms().saturating_add(expires_in * 1000);
    let interval = started.interval.clamp(1, MAX_INTERVAL_SECS);
    let view = LoginView {
        login_id,
        status: LoginStatus::Pending,
        user_code: Some(user_code),
        verification_uri: Some(uri),
        verification_uri_complete: Some(complete),
        expires_at_ms: Some(expires_at_ms),
        detail: None,
        reason: None,
        email: None,
        seat_tier: None,
        tamma_ai_enabled: None,
        device_registered: None,
    };
    Ok((device_code, view, interval, expires_at_ms))
}

impl LoginFlow {
    /// Polls until approved / denied / expired / cancelled, then records the outcome.
    pub(crate) async fn run(self, device_code: Zeroizing<String>, interval: u64, deadline_ms: u64) {
        let outcome = self.poll_loop(device_code, interval, deadline_ms).await;
        self.finish(outcome);
    }

    async fn poll_loop(
        &self,
        mut device_code: Zeroizing<String>,
        interval: u64,
        mut deadline_ms: u64,
    ) -> Outcome {
        let mut interval = interval.clamp(1, MAX_INTERVAL_SECS);
        let mut failures = 0u32;
        let mut retried = self.initial_retried;
        let mut current_device = match self.device.current() {
            Ok(d) => d,
            Err(e) => return Outcome::Failed(e.stable_code()),
        };
        loop {
            let secs = u32::try_from(interval).unwrap_or(60);
            tokio::select! {
                _ = self.cancel.cancelled() => return Outcome::Cancelled,
                _ = tokio::time::sleep(self.poll_unit.saturating_mul(secs)) => {}
            }
            if now_ms() >= deadline_ms {
                return Outcome::Expired;
            }
            let polled = tokio::select! {
                _ = self.cancel.cancelled() => return Outcome::Cancelled,
                r = self.auth.poll(&device_code, &current_device) => r,
            };
            match polled {
                Ok(PollResponse::Pending) => failures = 0,
                Ok(PollResponse::SlowDown { interval: asked }) => {
                    failures = 0;
                    interval = asked.unwrap_or(0).max(interval + 5).min(MAX_INTERVAL_SECS);
                }
                Ok(PollResponse::Denied { reason }) => {
                    let reason = sanitize_reason(reason);
                    if !retried && is_rotatable_denial_reason(reason.as_deref()) {
                        retried = true;
                        let new_device = match self.device.rotate() {
                            Ok(d) => d,
                            Err(e) => return Outcome::Failed(e.stable_code()),
                        };
                        let _ = self.store.set_device_registered(false);
                        let started = tokio::select! {
                            _ = self.cancel.cancelled() => return Outcome::Cancelled,
                            r = self.auth.start(&new_device, self.label.as_deref()) => r,
                        };
                        let started = match started {
                            Ok(s) => s,
                            Err(e) => return Outcome::Failed(e.stable_code()),
                        };
                        let (next_code, mut next_view, next_interval, next_deadline) =
                            match accept_start(
                                started,
                                self.allow_insecure_http,
                                self.login_id.clone(),
                                self.auth.base_url(),
                            ) {
                                Ok(v) => v,
                                Err(e) => return Outcome::Failed(e.stable_code()),
                            };
                        next_view.reason = reason.clone();
                        self.update_pending(next_view);
                        tracing::info!(
                            login_id = %self.login_id,
                            reason = ?reason,
                            old_device_id = %current_device.device_id(),
                            new_device_id = %new_device.device_id(),
                            "device identity rotated after denial; restarting sign-in once"
                        );
                        current_device = new_device;
                        device_code = next_code;
                        interval = next_interval.clamp(1, MAX_INTERVAL_SECS);
                        deadline_ms = next_deadline;
                        failures = 0;
                        continue;
                    }
                    return Outcome::Denied(reason);
                }
                Ok(PollResponse::Expired) => return Outcome::Expired,
                Ok(PollResponse::Approved(seat)) => {
                    return match self.complete(seat, &current_device).await {
                        Ok(done) => Outcome::Completed(done),
                        Err(e) => Outcome::Failed(e.stable_code()),
                    }
                }
                Err(e)
                    if e.is_transient()
                        || matches!(e.http_status(), Some(429) | Some(500..=599)) =>
                {
                    failures += 1;
                    if failures >= MAX_POLL_FAILURES {
                        return Outcome::Failed(e.stable_code());
                    }
                }
                Err(e) => return Outcome::Failed(e.stable_code()),
            }
        }
    }

    /// Signs in at the OpenID Connect sign-in service, then trades its access token for a
    /// seat at the portal.
    pub(crate) async fn run_issuer(self, start: IssuerStart) {
        let outcome = self.issuer_flow(start).await;
        self.finish(outcome);
    }

    async fn issuer_flow(&self, start: IssuerStart) -> Outcome {
        let Some(iss) = self.issuer.as_ref() else {
            return Outcome::Failed("BRAIN.PROTOCOL".into());
        };
        let (endpoints, mut device_code, mut interval, deadline_ms) = match start {
            IssuerStart::Device {
                endpoints,
                device_code,
                interval,
                deadline_ms,
            } => (endpoints, device_code, interval, deadline_ms),
            IssuerStart::Silent => {
                let endpoints = tokio::select! {
                    _ = self.cancel.cancelled() => return Outcome::Cancelled,
                    r = iss.client.discover() => match r {
                        Ok(ep) => ep,
                        Err(e) => return Outcome::Failed(e.stable_code()),
                    },
                };
                if let Some(outcome) = self.issuer_silent(iss, &endpoints).await {
                    return outcome;
                }
                // No usable refresh token: sign in with a device code.
                let started = tokio::select! {
                    _ = self.cancel.cancelled() => return Outcome::Cancelled,
                    r = iss.client.device_authorize(&endpoints) => r,
                };
                let accepted = started.and_then(|s| {
                    accept_start(
                        s,
                        self.allow_insecure_http,
                        self.login_id.clone(),
                        iss.client.issuer(),
                    )
                });
                match accepted {
                    Ok((code, view, interval, deadline)) => {
                        self.update_pending(view);
                        (endpoints, code, interval, deadline)
                    }
                    Err(e) => return Outcome::Failed(e.stable_code()),
                }
            }
        };
        let mut failures = 0u32;
        interval = interval.clamp(1, MAX_INTERVAL_SECS);
        loop {
            let secs = u32::try_from(interval).unwrap_or(60);
            tokio::select! {
                _ = self.cancel.cancelled() => return Outcome::Cancelled,
                _ = tokio::time::sleep(self.poll_unit.saturating_mul(secs)) => {}
            }
            if now_ms() >= deadline_ms {
                return Outcome::Expired;
            }
            let polled = tokio::select! {
                _ = self.cancel.cancelled() => return Outcome::Cancelled,
                r = iss.client.poll_device(&endpoints, &device_code) => r,
            };
            match polled {
                Ok(IssuerPoll::Pending) => failures = 0,
                Ok(IssuerPoll::SlowDown(asked)) => {
                    failures = 0;
                    interval = asked.unwrap_or(0).max(interval + 5).min(MAX_INTERVAL_SECS);
                }
                Ok(IssuerPoll::Denied) => return Outcome::Denied(None),
                Ok(IssuerPoll::Expired) => return Outcome::Expired,
                Ok(IssuerPoll::Tokens(tokens)) => {
                    device_code.zeroize();
                    return self.issuer_approved(iss, &endpoints, tokens).await;
                }
                Err(e)
                    if e.is_transient()
                        || matches!(e.http_status(), Some(429) | Some(500..=599)) =>
                {
                    failures += 1;
                    if failures >= MAX_POLL_FAILURES {
                        return Outcome::Failed(e.stable_code());
                    }
                }
                Err(e) => return Outcome::Failed(e.stable_code()),
            }
        }
    }

    /// Signs in with the refresh token in the vault. `None`: there is none, or the service
    /// refused it (it is deleted), so the person signs in again.
    async fn issuer_silent(
        &self,
        iss: &IssuerLogin,
        endpoints: &IssuerEndpoints,
    ) -> Option<Outcome> {
        let stored = iss.client.stored_refresh(iss.vault.as_ref())?;
        let refreshed = tokio::select! {
            _ = self.cancel.cancelled() => return Some(Outcome::Cancelled),
            r = iss.client.refresh(endpoints, &stored) => r,
        };
        drop(stored);
        match refreshed {
            Ok(tokens) => Some(self.issuer_approved(iss, endpoints, tokens).await),
            Err(RefreshFailure::Rejected) => {
                // Expired, revoked, or reused (the service revoked the whole family).
                if let Err(e) = iss.vault.delete(crate::oidc::VAULT_KEY) {
                    tracing::warn!(code = %e.stable_code(), "sign-in service vault delete failed");
                }
                tracing::info!(login_id = %self.login_id, "sign-in service refused the stored sign-in; signing in again");
                None
            }
            // Busy or unreachable: the token is kept for the next try.
            Err(RefreshFailure::Retry(e)) => Some(Outcome::Failed(e.stable_code())),
        }
    }

    /// Keeps the new refresh token in the vault and trades the access token for a seat. A
    /// rotatable denial (this device was revoked) rotates the device and tries once more with
    /// a fresh access token.
    async fn issuer_approved(
        &self,
        iss: &IssuerLogin,
        endpoints: &IssuerEndpoints,
        mut tokens: crate::oidc::IssuerTokens,
    ) -> Outcome {
        let mut retried = self.initial_retried;
        let mut device = match self.device.current() {
            Ok(d) => d,
            Err(e) => return Outcome::Failed(e.stable_code()),
        };
        loop {
            if let Some(rt) = tokens.refresh_token.as_deref() {
                if let Err(e) = iss.client.store_refresh(iss.vault.as_ref(), rt) {
                    tracing::warn!(code = %e.stable_code(), "sign-in service vault write failed");
                }
            }
            let exchanged = tokio::select! {
                _ = self.cancel.cancelled() => return Outcome::Cancelled,
                r = self.auth.exchange(&tokens.access_token, &device, self.label.as_deref()) => r,
            };
            match exchanged {
                Ok(PollResponse::Approved(seat)) => {
                    return match self.complete(seat, &device).await {
                        Ok(done) => Outcome::Completed(done),
                        Err(e) => Outcome::Failed(e.stable_code()),
                    }
                }
                Ok(PollResponse::Denied { reason }) => {
                    let reason = sanitize_reason(reason);
                    let rotatable = is_rotatable_denial_reason(reason.as_deref());
                    let next = tokens.refresh_token.take();
                    let (true, false, Some(rt)) = (rotatable, retried, next) else {
                        // A final refusal: a silent retry would only be refused again.
                        forget_issuer_token(iss);
                        return Outcome::Denied(reason);
                    };
                    retried = true;
                    let new_device = match self.device.rotate() {
                        Ok(d) => d,
                        Err(e) => return Outcome::Failed(e.stable_code()),
                    };
                    let _ = self.store.set_device_registered(false);
                    tracing::info!(
                        login_id = %self.login_id,
                        reason = ?reason,
                        old_device_id = %device.device_id(),
                        new_device_id = %new_device.device_id(),
                        "device identity rotated after denial; exchanging once more"
                    );
                    device = new_device;
                    tokens = match iss.client.refresh(endpoints, &rt).await {
                        Ok(t) => t,
                        Err(RefreshFailure::Rejected) => {
                            let _ = iss.vault.delete(crate::oidc::VAULT_KEY);
                            return Outcome::Denied(reason);
                        }
                        Err(RefreshFailure::Retry(e)) => return Outcome::Failed(e.stable_code()),
                    };
                }
                Ok(_) => return Outcome::Failed("BRAIN.PROTOCOL".into()),
                Err(e) => {
                    // The portal refused for good (`400`, `401`, `403`, `404`, `409`): keep
                    // nothing that would retry silently. Busy or unreachable: keep the token.
                    let permanent = matches!(e.http_status(), Some(400..=499))
                        && !matches!(e.http_status(), Some(408 | 429));
                    if permanent {
                        forget_issuer_token(iss);
                    }
                    if is_email_in_use(&e) {
                        return Outcome::Denied(Some(EMAIL_IN_USE.into()));
                    }
                    return Outcome::Failed(e.stable_code());
                }
            }
        }
    }

    fn update_pending(&self, view: LoginView) {
        if let Ok(mut slot) = self.slot.lock() {
            if let Some(entry) = slot.as_mut().filter(|e| e.view.login_id == self.login_id) {
                entry.view = view;
            }
        }
    }

    /// Stores the approved seat (origin-bound, in the OS keychain) and, when Tamma AI is ON and the seat
    /// includes it, registers this device with the Brain.
    async fn complete(
        &self,
        mut seat: ApprovedSeat,
        device: &Arc<DeviceIdentity>,
    ) -> BrainResult<Completed> {
        let seat_value = Zeroizing::new(std::mem::take(&mut seat.seat_jwt));
        let refresh_value = Zeroizing::new(std::mem::take(&mut seat.refresh_token));
        if !valid_opaque(&seat_value) || !valid_opaque(&refresh_value) {
            return Err(BrainClientError::Protocol(
                "device/poll: malformed sign-in values".into(),
            ));
        }
        let email = seat
            .email
            .as_deref()
            .and_then(sanitize_email)
            .or_else(|| unverified_seat_email(&seat_value));
        let mut brain_origin = self.brain_origin.clone();
        if let Some(raw) = seat.brain_url.as_deref() {
            match validate_brain_url(raw, self.allow_insecure_http) {
                Ok(n) if n != brain_origin && self.adopt_brain_url => {
                    (self.cancel_runs)();
                    self.store.set_url(&n)?;
                    brain_origin = n;
                }
                Ok(_) => {}
                Err(_) => tracing::warn!("ignoring an invalid brain_url from the identity portal"),
            }
        }
        // Signing in as another seat, or at another gateway, forgets the previous seat's GitHub
        // updates (installation, bindings and its event cursor).
        let previous = self.session.load_any().ok().flatten();
        if crate::github_app::seat_changed(previous.as_ref(), &brain_origin, &seat_value) {
            self.store.gh_reset()?;
        }
        drop(previous);
        {
            let _guard = self.refresh_lock.lock().await;
            self.session.save_session(&SeatSession {
                brain_origin: brain_origin.clone(),
                auth_origin: Some(self.auth.base_url().to_owned()),
                seat_jwt: seat_value.clone(),
                refresh_token: Some(refresh_value),
                expires_at_ms: Some(seat.expires_at_ms),
                seat_tier: Some(seat.seat_tier),
                tamma_ai_enabled: Some(seat.tamma_ai_enabled),
                email: email.clone(),
            })?;
        }
        self.seat_changed.notify_one();
        self.store
            .set_seat_tier(unverified_seat_tier(&seat_value).unwrap_or(seat.seat_tier))?;
        // A new seat may belong to another account: registration must be re-proven.
        self.store.set_device_registered(false)?;
        tracing::info!(
            login_id = %self.login_id,
            seat_tier = seat.seat_tier.as_str(),
            "tamma desktop sign-in approved"
        );
        let mut done = Completed {
            seat_tier: seat.seat_tier,
            tamma_ai_enabled: seat.tamma_ai_enabled,
            device_registered: false,
            email,
            detail: None,
        };
        // Mode invariant: the Brain is contacted only while Tamma AI is ON and consent accepted.
        if seat.tamma_ai_enabled
            && self.store.settings()?.tamma_ai_enabled
            && self.store.workflow_consent()?
        {
            let brain = RemoteWorkflowBrain::new(
                self.http.clone(),
                brain_origin,
                device.clone(),
                Some(seat_value),
                self.store.clone(),
            );
            // The seat's tier and engine choice pick the path (`/v1/lite/devices/register`
            // for a paid seat that chose Lite).
            let registered = match brain.route().await {
                Ok(route) => brain.register_and_record(route, self.label.clone()).await,
                Err(e) => Err(e),
            };
            match registered {
                Ok(_) => done.device_registered = true,
                Err(BrainClientError::ConsentRequired) => {}
                Err(e) => done.detail = Some(e.stable_code()),
            }
        }
        Ok(done)
    }

    fn finish(&self, outcome: Outcome) {
        let Ok(mut slot) = self.slot.lock() else {
            return;
        };
        let Some(entry) = slot.as_mut().filter(|e| e.view.login_id == self.login_id) else {
            return;
        };
        let v = &mut entry.view;
        let status = match outcome {
            Outcome::Completed(done) => {
                v.seat_tier = Some(done.seat_tier);
                v.tamma_ai_enabled = Some(done.tamma_ai_enabled);
                v.device_registered = Some(done.device_registered);
                v.email = done.email;
                v.reason = None;
                v.detail = done.detail;
                LoginStatus::Completed
            }
            Outcome::Denied(reason) => {
                v.reason = reason;
                LoginStatus::Denied
            }
            Outcome::Expired => {
                v.reason = None;
                LoginStatus::Expired
            }
            Outcome::Cancelled => {
                v.reason = None;
                LoginStatus::Cancelled
            }
            Outcome::Failed(code) => {
                v.reason = None;
                v.detail = Some(code);
                LoginStatus::Failed
            }
        };
        v.status = status;
        // The code and link are useful only while the sign-in is pending.
        v.user_code = None;
        v.verification_uri = None;
        v.verification_uri_complete = None;
        tracing::info!(
            login_id = %self.login_id,
            status = ?status,
            reason = ?v.reason,
            "tamma desktop sign-in finished"
        );
    }
}

#[cfg(test)]
#[path = "../tests/unit/auth_flow_recovery.rs"]
mod auth_flow_recovery;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_bearer_waiting_for_a_refresh_never_returns_another_seats_value() {
        let Ok(dir) = tempfile::tempdir() else { return };
        let vault: Arc<dyn SeatVault> = Arc::new(crate::seat_vault::MemorySeatVault::new());
        let identity =
            DeviceIdentity::load_or_create(dir.path(), &*vault).unwrap_or_else(|_| unreachable!());
        let device =
            DeviceSlot::with_identity(dir.path().to_path_buf(), vault.clone(), Arc::new(identity));
        let session = SessionStore::new(dir.path(), vault);
        let store = Arc::new(BrainStore::open_in_memory().unwrap_or_else(|_| unreachable!()));
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let (origin, portal) = ("https://brain.example", "https://portal.example");
        let save = |sub: &str| {
            let claims = serde_json::json!({"tid": "t1", "sub": sub});
            let seat = [
                "h.",
                &crate::device::b64e(claims.to_string().as_bytes()),
                ".s",
            ]
            .concat();
            session
                .save_session(&SeatSession {
                    brain_origin: origin.into(),
                    auth_origin: Some(portal.into()),
                    seat_jwt: Zeroizing::new(seat),
                    refresh_token: Some(Zeroizing::new(format!(
                        "rt-{}",
                        uuid::Uuid::new_v4().simple()
                    ))),
                    // Due for a refresh, so the request queues on the refresh lock.
                    expires_at_ms: Some(now_ms() + 1_000),
                    seat_tier: Some(SeatTier::Pro),
                    tamma_ai_enabled: Some(true),
                    email: None,
                })
                .is_ok()
        };
        assert!(save("seat-a"));
        let auth = SeatAuth::new(
            session.clone(),
            origin.into(),
            Some(DeviceAuthClient::new(reqwest::Client::new(), portal.into())),
            device,
            store,
            lock.clone(),
            tokio_util::task::TaskTracker::new(),
        );
        let held = lock.lock().await;
        let waiting = tokio::spawn(async move { auth.bearer().await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        // Another request refreshed into seat B while A's request waited.
        assert!(save("seat-b"));
        drop(held);
        let got = waiting.await.ok();
        assert!(
            matches!(got, Some(Err(BrainClientError::Cancelled))),
            "A's request must fail, not carry B's value"
        );
    }

    /// A device key that can't be read (a keychain locked after the sign-in was read) fails the
    /// refresh before the refresh value leaves the stored session: nothing is sent, nothing lost.
    #[tokio::test]
    async fn a_locked_device_key_keeps_the_unused_refresh_value() {
        let Ok(dir) = tempfile::tempdir() else { return };
        let session_vault: Arc<dyn SeatVault> = Arc::new(crate::seat_vault::MemorySeatVault::new());
        let locked = Arc::new(crate::seat_vault::MemorySeatVault::new());
        locked.set_locked(true);
        let device = DeviceSlot::new(dir.path().to_path_buf(), locked.clone());
        let session = SessionStore::new(dir.path(), session_vault);
        let store = Arc::new(BrainStore::open_in_memory().unwrap_or_else(|_| unreachable!()));
        let (origin, portal) = ("https://brain.example", "https://127.0.0.1:9");
        let fixture_r = ["rt-", "unused"].concat();
        assert!(session
            .save_session(&SeatSession {
                brain_origin: origin.into(),
                auth_origin: Some(portal.into()),
                seat_jwt: Zeroizing::new("h.e30.s".into()),
                refresh_token: Some(Zeroizing::new(fixture_r.clone())),
                // Expired, so the refresh's own error comes back.
                expires_at_ms: Some(now_ms().saturating_sub(1)),
                seat_tier: None,
                tamma_ai_enabled: Some(true),
                email: None,
            })
            .is_ok());
        let auth = SeatAuth::new(
            session.clone(),
            origin.into(),
            Some(DeviceAuthClient::new(reqwest::Client::new(), portal.into())),
            device,
            store,
            Arc::new(tokio::sync::Mutex::new(())),
            tokio_util::task::TaskTracker::new(),
        );
        assert!(matches!(
            auth.bearer().await,
            Err(BrainClientError::KeychainUnavailable)
        ));
        let kept = session.load_any().ok().flatten();
        assert_eq!(
            kept.and_then(|s| s.refresh_token)
                .as_deref()
                .map(String::as_str),
            Some(fixture_r.as_str())
        );
        assert!(!session.refreshing());
    }

    #[test]
    fn verification_links_must_be_tls_and_free_of_secrets() {
        let dc = "dc-123456";
        assert!(validate_verification_uri("https://desktop.tamma.dev/device", false, dc).is_ok());
        assert!(validate_verification_uri(
            "https://desktop.tamma.dev/device?user_code=ABCD-EFGH",
            false,
            dc
        )
        .is_ok());
        assert!(validate_verification_uri("http://127.0.0.1:9/device", false, dc).is_ok());
        assert!(validate_verification_uri("http://desktop.example/device", false, dc).is_err());
        assert!(validate_verification_uri("javascript:alert(1)", false, dc).is_err());
        assert!(validate_verification_uri("https://u:p@desktop.tamma.dev/", false, dc).is_err());
        assert!(validate_verification_uri("https://desktop.tamma.dev/#x", false, dc).is_err());
        for key in [
            "device_code",
            "access_token",
            "Session",
            "id_jwt",
            "client_secret",
        ] {
            let url = format!("https://desktop.tamma.dev/device?{key}=v");
            assert!(validate_verification_uri(&url, false, dc).is_err(), "{key}");
        }
        assert!(
            validate_verification_uri("https://desktop.tamma.dev/d/dc-123456", false, dc).is_err()
        );
    }

    #[test]
    fn secret_bearing_dtos_never_debug_their_values() {
        let seat: ApprovedSeat = serde_json::from_str(
            r#"{"seat_jwt":"S3AT","refresh_token":"R0T","expires_at_ms":1,"seat_tier":"pro","tamma_ai_enabled":true}"#,
        )
        .unwrap();
        let shown = format!("{seat:?}");
        assert!(!shown.contains("S3AT") && !shown.contains("R0T"));
        let p: PollResponse =
            serde_json::from_str(r#"{"status":"slow_down","interval":9}"#).unwrap();
        assert!(matches!(p, PollResponse::SlowDown { interval: Some(9) }));
        assert!(serde_json::from_str::<PollResponse>(r#"{"status":"weird"}"#).is_err());
    }

    #[test]
    fn a_borrowed_device_is_never_rotated() {
        let Ok(dir) = tempfile::tempdir() else { return };
        let vault: Arc<dyn SeatVault> = Arc::new(crate::seat_vault::MemorySeatVault::new());
        let identity =
            DeviceIdentity::load_or_create(dir.path(), &*vault).unwrap_or_else(|_| unreachable!());
        let id = identity.device_id().to_owned();
        let slot = DeviceSlot::with_identity(dir.path().to_path_buf(), vault, Arc::new(identity))
            .borrowed(true);
        let files = |d: &std::path::Path| {
            let mut names: Vec<_> = std::fs::read_dir(d)
                .map(|r| r.flatten().map(|e| e.file_name()).collect())
                .unwrap_or_default();
            names.sort();
            names
        };
        let before = files(dir.path());
        assert!(matches!(slot.rotate(), Err(BrainClientError::BorrowedSeat)));
        assert_eq!(slot.current().unwrap().device_id(), id);
        assert_eq!(files(dir.path()), before);
    }

    #[test]
    fn only_a_connect_failure_or_a_429_leaves_the_refresh_value_unused() {
        let api = |status| BrainClientError::Api {
            status,
            code: None,
            message: String::new(),
            retry_after_ms: None,
        };
        assert!(nothing_used_up(&BrainClientError::Transport(
            "connection failed".into()
        )));
        assert!(nothing_used_up(&api(429)));
        for status in [400, 401, 403, 408, 409, 422, 499, 500, 502, 503, 504] {
            assert!(!nothing_used_up(&api(status)), "{status}");
        }
        assert!(!nothing_used_up(&BrainClientError::OutcomeUnknown(
            "request timed out".into()
        )));
        assert!(!nothing_used_up(&BrainClientError::Protocol("x".into())));
    }
}
