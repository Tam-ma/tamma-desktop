//! A loopback mock of an OpenID Connect sign-in service (an OpenAuth issuer such as Hamza Labs
//! Auth), feature `mock`. It speaks the parts Tamma Desktop uses, the way the real service does:
//!
//! * `GET /.well-known/openid-configuration` and `GET /.well-known/jwks.json`;
//! * `POST /device_authorization` (RFC 8628; only clients registered for the device grant);
//! * `POST /token` with `urn:ietf:params:oauth:grant-type:device_code` (`authorization_pending`,
//!   `slow_down`, `access_denied`, `expired_token`; an approved code is redeemable once) and
//!   `refresh_token` (rotates on every use; a used token presented again within the grace
//!   window gets the same next tokens; after it, the reuse revokes the whole family with
//!   `invalid_grant`).
//!
//! Access tokens are opaque here: the mock portal checks them with [`IssuerLink::verify`]
//! (audience = client id, not expired). The ES256 signature check lives in the web portal and
//! is tested there against its own mock issuer.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::AsyncWriteExt as _;
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::device::now_ms;
use crate::mock::{read_request, Seen};
use crate::oidc::DEVICE_CODE_GRANT;

const ACCESS_TTL_MS: u64 = 15 * 60 * 1000;
const DEVICE_TTL_MS: u64 = 600 * 1000;
const REFRESH_GRACE_MS: u64 = 120 * 1000;

/// The person a sign-in belongs to (`properties.id`, `properties.email`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockUser {
    pub id: String,
    pub email: Option<String>,
}

#[derive(Debug)]
enum DeviceStatus {
    Pending,
    Approved(MockUser),
    Denied,
}

#[derive(Debug)]
struct DeviceGrant {
    client_id: String,
    user_code: String,
    status: DeviceStatus,
    expires_at_ms: u64,
}

#[derive(Debug)]
struct RefreshRec {
    family: u64,
    client_id: String,
    user: MockUser,
    used_at_ms: Option<u64>,
    next: Option<(String, String)>,
}

#[derive(Debug)]
struct AccessRec {
    client_id: String,
    user: MockUser,
    jti: String,
    exp_ms: u64,
}

#[derive(Debug, Default)]
struct IssuerState {
    seen: Vec<Seen>,
    /// Client ids registered with the device grant.
    device_clients: HashSet<String>,
    devices: HashMap<String, DeviceGrant>,
    order: Vec<String>,
    refresh: HashMap<String, RefreshRec>,
    revoked_families: HashSet<u64>,
    access: HashMap<String, AccessRec>,
    families: u64,
    counter: u64,
    reuse_detected: bool,
    grace_ms: Option<u64>,
    slow_down_next: bool,
    /// Answers for the next `/token` calls (status), before anything is looked at.
    token_failures: VecDeque<u16>,
    issued_access: Vec<String>,
    issued_refresh: Vec<String>,
    device_codes: Vec<String>,
    presented_refresh: Vec<String>,
    /// Replaces both verification links (to exercise client-side checks).
    verification_override: Option<String>,
}

/// What the mock portal needs to check an access token.
#[derive(Debug, Clone)]
pub struct IssuerLink {
    pub issuer: String,
    pub client_id: String,
    state: Arc<Mutex<IssuerState>>,
}

impl IssuerLink {
    /// The person and `jti` an access token proves, if it was issued for `client_id` and has
    /// not expired. `Err` carries a closed code.
    pub fn verify(&self, token: &str) -> Result<(MockUser, String), &'static str> {
        let st = self.state.lock().map_err(|_| "unavailable")?;
        let rec = st.access.get(token).ok_or("invalid_token")?;
        if rec.client_id != self.client_id {
            return Err("aud");
        }
        if rec.exp_ms <= now_ms() {
            return Err("exp");
        }
        Ok((rec.user.clone(), rec.jti.clone()))
    }
}

/// Running mock sign-in service.
#[derive(Debug)]
pub struct MockIssuer {
    addr: SocketAddr,
    client_id: String,
    state: Arc<Mutex<IssuerState>>,
    stop: CancellationToken,
}

#[derive(Clone)]
struct Ctx {
    base: Arc<String>,
    state: Arc<Mutex<IssuerState>>,
}

impl MockIssuer {
    /// Starts on `127.0.0.1:0` with one public client registered for the device grant.
    pub async fn start(desktop_client_id: &str) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let mut st = IssuerState::default();
        st.device_clients.insert(desktop_client_id.to_owned());
        let state = Arc::new(Mutex::new(st));
        let stop = CancellationToken::new();
        let ctx = Ctx {
            base: Arc::new(format!("http://{addr}")),
            state: state.clone(),
        };
        let token = stop.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = token.cancelled() => break,
                    accepted = listener.accept() => {
                        if let Ok((stream, _)) = accepted {
                            let ctx = ctx.clone();
                            tokio::spawn(async move { let _ = serve(stream, ctx).await; });
                        }
                    }
                }
            }
        });
        Ok(MockIssuer {
            addr,
            client_id: desktop_client_id.to_owned(),
            state,
            stop,
        })
    }

    /// The issuer: `http://127.0.0.1:<port>`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// For the mock portal.
    pub fn link(&self) -> IssuerLink {
        IssuerLink {
            issuer: self.url(),
            client_id: self.client_id.clone(),
            state: self.state.clone(),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut IssuerState) -> T) -> Option<T> {
        self.state.lock().ok().map(|mut g| f(&mut g))
    }

    fn latest(&self, f: impl FnOnce(&mut DeviceGrant)) -> bool {
        self.with(|s| {
            let Some(code) = s.order.last().cloned() else {
                return false;
            };
            match s.devices.get_mut(&code) {
                Some(d) => {
                    f(d);
                    true
                }
                None => false,
            }
        })
        .unwrap_or(false)
    }

    /// The person approves the latest device code at `/activate`.
    pub fn approve_latest(&self, user: MockUser) -> bool {
        self.latest(|d| d.status = DeviceStatus::Approved(user))
    }

    pub fn deny_latest(&self) -> bool {
        self.latest(|d| d.status = DeviceStatus::Denied)
    }

    pub fn expire_latest(&self) -> bool {
        self.latest(|d| d.expires_at_ms = 0)
    }

    pub fn latest_user_code(&self) -> Option<String> {
        self.with(|s| {
            let code = s.order.last()?;
            s.devices.get(code).map(|d| d.user_code.clone())
        })
        .flatten()
    }

    /// The next device-code poll answers `slow_down`.
    pub fn slow_down_next(&self) {
        self.with(|s| s.slow_down_next = true);
    }

    /// The next `times` calls to `/token` answer `status` (`503 temporarily_unavailable`
    /// keeps a refresh token unspent, like the real service).
    pub fn fail_token(&self, status: u16, times: usize) {
        self.with(|s| {
            for _ in 0..times {
                s.token_failures.push_back(status);
            }
        });
    }

    /// Answers device authorization with this verification link instead of `/activate`.
    pub fn set_verification_uri(&self, uri: &str) {
        self.with(|s| s.verification_override = Some(uri.to_owned()));
    }

    /// The refresh grace window (default 120 s).
    pub fn set_grace_ms(&self, ms: u64) {
        self.with(|s| s.grace_ms = Some(ms));
    }

    /// Revokes every refresh family (a suspension or "sign out everywhere" at the service).
    pub fn revoke_all(&self) {
        self.with(|s| {
            let families: Vec<u64> = s.refresh.values().map(|r| r.family).collect();
            s.revoked_families.extend(families);
        });
    }

    pub fn reuse_detected(&self) -> bool {
        self.with(|s| s.reuse_detected).unwrap_or(false)
    }

    pub fn issued_access(&self) -> Vec<String> {
        self.with(|s| s.issued_access.clone()).unwrap_or_default()
    }

    pub fn issued_refresh(&self) -> Vec<String> {
        self.with(|s| s.issued_refresh.clone()).unwrap_or_default()
    }

    pub fn device_codes(&self) -> Vec<String> {
        self.with(|s| s.device_codes.clone()).unwrap_or_default()
    }

    /// Every refresh token presented to `/token`, in order.
    pub fn presented_refresh(&self) -> Vec<String> {
        self.with(|s| s.presented_refresh.clone())
            .unwrap_or_default()
    }

    pub fn count(&self, path: &str) -> usize {
        self.with(|s| s.seen.iter().filter(|x| x.path == path).count())
            .unwrap_or(0)
    }
}

impl Drop for MockIssuer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn serve(mut stream: TcpStream, ctx: Ctx) -> std::io::Result<()> {
    let Some(req) = read_request(&mut stream).await? else {
        return Ok(());
    };
    let (status, body) = handle(&ctx, &req.method, &req.path, &req.body);
    if let Ok(mut s) = ctx.state.lock() {
        s.seen.push(Seen {
            method: req.method.clone(),
            path: req.path.clone(),
            status,
        });
    }
    let text = body.to_string();
    let reply = format!(
        "HTTP/1.1 {status} MOCK\r\ncontent-type: application/json\r\ncache-control: no-store\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
        text.len()
    );
    stream.write_all(reply.as_bytes()).await?;
    stream.shutdown().await
}

fn err(status: u16, error: &str) -> (u16, Value) {
    (status, json!({"error": error, "error_description": error}))
}

fn form(body: &[u8]) -> HashMap<String, String> {
    let text = String::from_utf8_lossy(body);
    reqwest::Url::parse(&format!("http://x/?{text}"))
        .map(|u| u.query_pairs().into_owned().collect())
        .unwrap_or_default()
}

fn random_hex() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Issues an access token and a refresh token in `family`.
fn issue(st: &mut IssuerState, client_id: &str, user: &MockUser, family: u64) -> Value {
    st.counter += 1;
    let access = format!("at-{}", random_hex());
    let refresh = format!("{}:{}", user.id, random_hex());
    st.access.insert(
        access.clone(),
        AccessRec {
            client_id: client_id.to_owned(),
            user: user.clone(),
            jti: format!("jti-{}", st.counter),
            exp_ms: now_ms() + ACCESS_TTL_MS,
        },
    );
    st.refresh.insert(
        refresh.clone(),
        RefreshRec {
            family,
            client_id: client_id.to_owned(),
            user: user.clone(),
            used_at_ms: None,
            next: None,
        },
    );
    st.issued_access.push(access.clone());
    st.issued_refresh.push(refresh.clone());
    json!({
        "access_token": access,
        "token_type": "bearer",
        "expires_in": ACCESS_TTL_MS / 1000,
        "refresh_token": refresh,
    })
}

fn handle(ctx: &Ctx, method: &str, path: &str, body: &[u8]) -> (u16, Value) {
    let Ok(mut st) = ctx.state.lock() else {
        return err(500, "server_error");
    };
    let iss = ctx.base.as_str();
    match (method, path) {
        ("GET", "/.well-known/openid-configuration") => (
            200,
            json!({
                "issuer": iss,
                "authorization_endpoint": format!("{iss}/authorize"),
                "token_endpoint": format!("{iss}/token"),
                "jwks_uri": format!("{iss}/.well-known/jwks.json"),
                "device_authorization_endpoint": format!("{iss}/device_authorization"),
                "response_types_supported": ["code"],
                "grant_types_supported": ["authorization_code", "refresh_token", "client_credentials", DEVICE_CODE_GRANT],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post", "none"],
            }),
        ),
        ("GET", "/.well-known/jwks.json") => (200, json!({"keys": []})),
        ("POST", "/device_authorization") => {
            let f = form(body);
            let client = f.get("client_id").cloned().unwrap_or_default();
            if !st.device_clients.contains(&client) {
                return err(400, "unauthorized_client");
            }
            let code = format!("dc-{}", random_hex());
            let hex = random_hex().to_ascii_uppercase();
            let user_code = format!("{}-{}", &hex[..4], &hex[4..8]);
            st.devices.insert(
                code.clone(),
                DeviceGrant {
                    client_id: client,
                    user_code: user_code.clone(),
                    status: DeviceStatus::Pending,
                    expires_at_ms: now_ms() + DEVICE_TTL_MS,
                },
            );
            st.order.push(code.clone());
            st.device_codes.push(code.clone());
            let page = st
                .verification_override
                .clone()
                .unwrap_or_else(|| format!("{iss}/activate"));
            (
                200,
                json!({
                    "device_code": code,
                    "user_code": user_code,
                    "verification_uri": page,
                    "verification_uri_complete": format!("{page}?user_code={user_code}"),
                    "expires_in": DEVICE_TTL_MS / 1000,
                    "interval": 5,
                }),
            )
        }
        ("POST", "/token") => {
            if let Some(status) = st.token_failures.pop_front() {
                return err(status, "temporarily_unavailable");
            }
            let f = form(body);
            match f.get("grant_type").map(String::as_str) {
                Some(DEVICE_CODE_GRANT) => device_grant(&mut st, &f),
                Some("refresh_token") => refresh_grant(&mut st, &f),
                _ => err(400, "unsupported_grant_type"),
            }
        }
        _ => err(404, "not_found"),
    }
}

fn device_grant(st: &mut IssuerState, f: &HashMap<String, String>) -> (u16, Value) {
    let code = f.get("device_code").cloned().unwrap_or_default();
    let client = f.get("client_id").cloned().unwrap_or_default();
    let Some(d) = st.devices.get(&code) else {
        return err(400, "invalid_grant");
    };
    if d.client_id != client {
        return err(400, "invalid_grant");
    }
    if d.expires_at_ms <= now_ms() {
        st.devices.remove(&code);
        return err(400, "expired_token");
    }
    match &d.status {
        DeviceStatus::Denied => {
            st.devices.remove(&code);
            err(400, "access_denied")
        }
        DeviceStatus::Approved(user) => {
            let user = user.clone();
            st.devices.remove(&code);
            st.families += 1;
            let family = st.families;
            (200, issue(st, &client, &user, family))
        }
        DeviceStatus::Pending => {
            if std::mem::take(&mut st.slow_down_next) {
                return (400, json!({"error": "slow_down", "interval": 10}));
            }
            err(400, "authorization_pending")
        }
    }
}

fn refresh_grant(st: &mut IssuerState, f: &HashMap<String, String>) -> (u16, Value) {
    let token = f.get("refresh_token").cloned().unwrap_or_default();
    let client = f.get("client_id").cloned().unwrap_or_default();
    st.presented_refresh.push(token.clone());
    let grace = st.grace_ms.unwrap_or(REFRESH_GRACE_MS);
    let Some(rec) = st.refresh.get(&token) else {
        return err(400, "invalid_grant");
    };
    if st.revoked_families.contains(&rec.family) || rec.client_id != client {
        return err(400, "invalid_grant");
    }
    let (family, user) = (rec.family, rec.user.clone());
    if let Some(used) = rec.used_at_ms {
        if now_ms().saturating_sub(used) < grace {
            if let Some((access, refresh)) = rec.next.clone() {
                return (
                    200,
                    json!({"access_token": access, "token_type": "bearer", "expires_in": ACCESS_TTL_MS / 1000, "refresh_token": refresh}),
                );
            }
        }
        // Reuse after the grace window: the whole family is revoked.
        st.reuse_detected = true;
        st.revoked_families.insert(family);
        return err(400, "invalid_grant");
    }
    let out = issue(st, &client, &user, family);
    let next = (
        out["access_token"].as_str().unwrap_or_default().to_owned(),
        out["refresh_token"].as_str().unwrap_or_default().to_owned(),
    );
    if let Some(rec) = st.refresh.get_mut(&token) {
        rec.used_at_ms = Some(now_ms());
        rec.next = Some(next);
    }
    (200, out)
}
