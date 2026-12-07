//! A loopback mock of the Tamma Desktop identity portal (feature `mock`), speaking the Wave
//! 16A wire contract: `/api/v1/device/start`, `/api/v1/device/poll`, `/api/v1/token/refresh`
//! and `/api/v1/token/revoke`.
//!
//! It is strict where the real portal is: polls and refreshes must carry the same
//! `device_id` + `key_thumbprint` the sign-in started with, an approved device code is
//! redeemable once, refresh values are single-use (presenting a rotated one revokes the whole
//! family) and revoked values stop working. Requests are bounded before parsing (shared
//! parser with [`crate::mock::MockBrain`]).
//!
//! Owner-made test seats: [`MockAuthServer::issue_enrollment_code`] hands out a one-time code
//! that `/api/v1/test-seats/enroll` accepts once, with a proof signed by the device key it
//! binds. That seat's refreshes then need the same kind of proof, over the refresh value.
//!
//! Minted seat values are compact `h.<claims>.s` strings whose claims carry `seat_tier` and
//! `cnf.jkt` (the device key thumbprint); each one is added to the shared
//! [`SeatLedger`] so a [`crate::mock::MockBrain`] built on the same ledger accepts it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::AsyncWriteExt as _;
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use ed25519_dalek::{Signature, VerifyingKey};

use crate::auth_flow::auth_paths;
use crate::device::{access_hash, b64d, b64e, key_thumbprint, now_ms, DpopClaims};
use crate::mock::{read_request, Request, SeatLedger, Seen};
use crate::mock_issuer::IssuerLink;
use crate::protocol::{SeatTier, DEVICE_KEY_HEADER, DPOP_HEADER};

/// Mock portal behaviour.
#[derive(Debug, Clone)]
pub struct MockAuthOptions {
    pub seat_tier: SeatTier,
    pub tamma_ai_enabled: bool,
    /// Lifetime of each minted seat value.
    pub seat_lifetime_ms: u64,
    /// Poll interval returned by `device/start` (seconds, scaled by the client's poll unit).
    pub interval: u64,
    /// Sign-in lifetime returned by `device/start` (seconds).
    pub expires_in: u64,
    /// `brain_url` returned with an approval.
    pub brain_url: Option<String>,
    /// Replaces the verification link (to exercise client-side validation).
    pub verification_uri_override: Option<String>,
    /// Optional account email returned with an approval (and embedded in the seat claims).
    pub email: Option<String>,
    /// Seat id (`sub`) of minted seats; the device id when unset.
    pub subject: Option<String>,
    /// Tenant id (`tid`) of minted seats; none when unset.
    pub tenant: Option<String>,
    /// How long `token/refresh` waits before answering.
    pub refresh_delay_ms: u64,
}

impl Default for MockAuthOptions {
    fn default() -> Self {
        MockAuthOptions {
            seat_tier: SeatTier::Pro,
            tamma_ai_enabled: true,
            seat_lifetime_ms: 3_600_000,
            interval: 1,
            expires_in: 600,
            brain_url: None,
            verification_uri_override: None,
            email: None,
            subject: None,
            tenant: None,
            refresh_delay_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Pending,
    Approved,
    Denied,
    Expired,
}

#[derive(Debug)]
struct PendingLogin {
    user_code: String,
    device_id: String,
    thumb: String,
    decision: Decision,
    deny_reason: Option<String>,
    slow_down: bool,
    redeemed: bool,
}

#[derive(Debug)]
struct RefreshEntry {
    device_id: String,
    thumb: String,
    active: bool,
    /// A test seat's device key: its refreshes must carry a proof signed with it.
    test_seat_key: Option<VerifyingKey>,
}

#[derive(Debug, Default)]
struct AuthState {
    seen: Vec<Seen>,
    logins: HashMap<String, PendingLogin>,
    order: Vec<String>,
    device_ids: Vec<String>,
    revoked_devices: HashSet<String>,
    refresh: HashMap<String, RefreshEntry>,
    minted_seats: Vec<String>,
    minted_refresh: Vec<String>,
    labels: Vec<Option<String>>,
    counter: u32,
    reuse_detected: bool,
    revoked: u32,
    /// Every refresh value presented to `token/refresh`, in order.
    presented_refresh: Vec<String>,
    /// Answers for the next `token/refresh` calls (status, code), before the value is checked.
    refresh_failures: VecDeque<(u16, String)>,
    /// The next this many `token/refresh` calls are carried out but never answered.
    lost_refresh_answers: usize,
    /// The sign-in service the portal names in `sign-in/config` (none: the portal flow only).
    issuer: Option<IssuerLink>,
    /// Access-token ids already traded for a seat (each is used once).
    used_jtis: HashSet<String>,
    /// `properties.id` of every person whose access token was traded, in order.
    exchanged_users: Vec<String>,
    /// Denial reasons for the next exchanges.
    exchange_denials: VecDeque<String>,
    /// Error answers `(status, error)` for the next exchanges, after the token is used.
    exchange_failures: VecDeque<(u16, String)>,
    /// Test-seat enrollment codes: code → used.
    enrollment_codes: HashMap<String, bool>,
    /// `token/refresh` calls that carried a key proof (customers' included).
    refresh_proofs: usize,
}

/// Running mock portal.
#[derive(Debug)]
pub struct MockAuthServer {
    addr: SocketAddr,
    state: Arc<Mutex<AuthState>>,
    opts: Arc<Mutex<MockAuthOptions>>,
    stop: CancellationToken,
}

#[derive(Clone)]
struct Ctx {
    base: Arc<String>,
    state: Arc<Mutex<AuthState>>,
    opts: Arc<Mutex<MockAuthOptions>>,
    ledger: SeatLedger,
}

impl MockAuthServer {
    /// Starts on `127.0.0.1:0`; minted seats are added to `ledger`.
    pub async fn start(ledger: SeatLedger, opts: MockAuthOptions) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let state = Arc::new(Mutex::new(AuthState::default()));
        let opts = Arc::new(Mutex::new(opts));
        let stop = CancellationToken::new();
        let ctx = Ctx {
            base: Arc::new(format!("http://{addr}")),
            state: state.clone(),
            opts: opts.clone(),
            ledger,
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
        Ok(MockAuthServer {
            addr,
            state,
            opts,
            stop,
        })
    }

    /// `http://127.0.0.1:<port>`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn with<T>(&self, f: impl FnOnce(&mut AuthState) -> T) -> Option<T> {
        self.state.lock().ok().map(|mut g| f(&mut g))
    }

    fn decide_latest(&self, d: Decision) -> bool {
        self.with(|s| {
            let Some(code) = s.order.last().cloned() else {
                return false;
            };
            match s.logins.get_mut(&code) {
                Some(l) if l.decision == Decision::Pending => {
                    l.decision = d;
                    true
                }
                _ => false,
            }
        })
        .unwrap_or(false)
    }

    /// The user approves the most recent sign-in in the browser.
    pub fn approve_latest(&self) -> bool {
        self.decide_latest(Decision::Approved)
    }

    /// The user denies the most recent sign-in.
    pub fn deny_latest(&self) -> bool {
        self.decide_latest(Decision::Denied)
    }

    /// Denies the most recent sign-in with an explicit `reason` (e.g. `user_denied`,
    /// `device_revoked`, `device_key_conflict`).
    pub fn deny_latest_with_reason(&self, reason: &str) -> bool {
        self.with(|s| {
            let Some(code) = s.order.last().cloned() else {
                return false;
            };
            match s.logins.get_mut(&code) {
                Some(l) if l.decision == Decision::Pending => {
                    l.decision = Decision::Denied;
                    l.deny_reason = Some(reason.to_owned());
                    true
                }
                _ => false,
            }
        })
        .unwrap_or(false)
    }

    /// Tombstones `device_id` server-side so any subsequent poll for it returns
    /// `{"status": "denied", "reason": "device_revoked"}` even if approved in the browser.
    pub fn tombstone_device(&self, device_id: &str) {
        self.with(|s| {
            s.revoked_devices.insert(device_id.to_owned());
        });
    }

    /// Every `device_id` received by `device/start`, oldest first.
    pub fn started_device_ids(&self) -> Vec<String> {
        self.with(|s| s.device_ids.clone()).unwrap_or_default()
    }

    /// The most recent sign-in expires server-side.
    pub fn expire_latest(&self) -> bool {
        self.decide_latest(Decision::Expired)
    }

    /// The next poll of the most recent sign-in answers `slow_down`.
    pub fn slow_down_latest(&self) {
        self.with(|s| {
            if let Some(code) = s.order.last().cloned() {
                if let Some(l) = s.logins.get_mut(&code) {
                    l.slow_down = true;
                }
            }
        });
    }

    /// The owner issues a one-time test-seat enrollment code (`tse_` + 43 base64url chars).
    pub fn issue_enrollment_code(&self) -> String {
        let mut raw = [0u8; 32];
        getrandom::getrandom(&mut raw).unwrap_or_default();
        let code = ["tse_", &b64e(&raw)].concat();
        let _ = self.with(|s| s.enrollment_codes.insert(code.clone(), false));
        code
    }

    /// Every enrollment code issued (for leak assertions).
    pub fn enrollment_codes(&self) -> Vec<String> {
        self.with(|s| s.enrollment_codes.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// How many `token/refresh` calls carried a key proof.
    pub fn refresh_proofs(&self) -> usize {
        self.with(|s| s.refresh_proofs).unwrap_or(0)
    }

    /// The user code of the most recent sign-in.
    pub fn latest_user_code(&self) -> Option<String> {
        self.with(|s| {
            s.order
                .last()
                .and_then(|c| s.logins.get(c))
                .map(|l| l.user_code.clone())
        })
        .flatten()
    }

    /// Every device code issued (for leak assertions).
    pub fn device_codes(&self) -> Vec<String> {
        self.with(|s| s.order.clone()).unwrap_or_default()
    }

    /// Every seat value minted, oldest first.
    pub fn minted_seats(&self) -> Vec<String> {
        self.with(|s| s.minted_seats.clone()).unwrap_or_default()
    }

    /// Every refresh value minted, oldest first.
    pub fn minted_refresh(&self) -> Vec<String> {
        self.with(|s| s.minted_refresh.clone()).unwrap_or_default()
    }

    /// Labels received by `device/start`.
    pub fn labels(&self) -> Vec<Option<String>> {
        self.with(|s| s.labels.clone()).unwrap_or_default()
    }

    /// Whether a rotated refresh value was ever presented again.
    pub fn reuse_detected(&self) -> bool {
        self.with(|s| s.reuse_detected).unwrap_or(false)
    }

    /// Every refresh value presented to `token/refresh`, in order.
    pub fn presented_refresh(&self) -> Vec<String> {
        self.with(|s| s.presented_refresh.clone())
            .unwrap_or_default()
    }

    /// The next `times` `token/refresh` calls fail with `status` and `code` (the presented
    /// value stays usable).
    pub fn fail_refreshes(&self, status: u16, code: &str, times: usize) {
        let _ = self.with(|s| {
            for _ in 0..times {
                s.refresh_failures.push_back((status, code.to_owned()));
            }
        });
    }

    /// The next `times` `token/refresh` calls rotate the value as usual, then close the
    /// connection without answering (the answer is lost).
    pub fn lose_refresh_answers(&self, times: usize) {
        let _ = self.with(|s| s.lost_refresh_answers += times);
    }

    /// `token/refresh` waits this long before answering.
    pub fn set_refresh_delay_ms(&self, ms: u64) {
        if let Ok(mut o) = self.opts.lock() {
            o.refresh_delay_ms = ms;
        }
    }

    /// Number of refresh values revoked through `token/revoke`.
    pub fn revoked_count(&self) -> u32 {
        self.with(|s| s.revoked).unwrap_or(0)
    }

    /// Changes the lifetime of seats minted from now on.
    pub fn set_seat_lifetime_ms(&self, ms: u64) {
        if let Ok(mut o) = self.opts.lock() {
            o.seat_lifetime_ms = ms;
        }
    }

    /// Changes the tier of seats minted from now on (a refresh can then move the seat between
    /// free and paid).
    pub fn set_seat_tier(&self, tier: SeatTier) {
        if let Ok(mut o) = self.opts.lock() {
            o.seat_tier = tier;
        }
    }

    /// Changes the seat and tenant ids of seats minted from now on (a refresh can then turn
    /// into another seat).
    pub fn set_identity(&self, subject: Option<&str>, tenant: Option<&str>) {
        if let Ok(mut o) = self.opts.lock() {
            o.subject = subject.map(str::to_owned);
            o.tenant = tenant.map(str::to_owned);
        }
    }

    /// Every request received so far.
    pub fn seen(&self) -> Vec<Seen> {
        self.with(|s| s.seen.clone()).unwrap_or_default()
    }

    /// Names `link`'s sign-in service in `sign-in/config` and accepts its access tokens at
    /// `device/oidc/exchange`.
    pub fn use_issuer(&self, link: IssuerLink) {
        self.with(|s| s.issuer = Some(link));
    }

    /// The next exchange is denied with `reason`.
    pub fn deny_next_exchange(&self, reason: &str) {
        self.with(|s| s.exchange_denials.push_back(reason.to_owned()));
    }

    /// The next exchange answers `status` with `{ "error": error }`, like the portal.
    pub fn fail_next_exchange(&self, status: u16, error: &str) {
        self.with(|s| s.exchange_failures.push_back((status, error.to_owned())));
    }

    /// `properties.id` of every person whose access token was traded for a seat.
    pub fn exchanged_users(&self) -> Vec<String> {
        self.with(|s| s.exchanged_users.clone()).unwrap_or_default()
    }

    pub fn count(&self, path: &str) -> usize {
        self.seen().iter().filter(|s| s.path == path).count()
    }

    pub fn stop(&self) {
        self.stop.cancel();
    }
}

impl Drop for MockAuthServer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn serve(mut stream: TcpStream, ctx: Ctx) -> std::io::Result<()> {
    let Some(req) = read_request(&mut stream).await? else {
        return Ok(());
    };
    let refresh = req.path == auth_paths::TOKEN_REFRESH;
    if refresh {
        let delay = ctx.opts.lock().map(|o| o.refresh_delay_ms).unwrap_or(0);
        if delay > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
    }
    let (status, body) = handle(&ctx, &req);
    let mut lose = false;
    if let Ok(mut s) = ctx.state.lock() {
        s.seen.push(Seen {
            method: req.method.clone(),
            path: req.path.clone(),
            status,
        });
        if refresh && s.lost_refresh_answers > 0 {
            s.lost_refresh_answers -= 1;
            lose = true;
        }
    }
    if lose {
        return Ok(());
    }
    let text = body.to_string();
    let reply = format!(
        "HTTP/1.1 {status} MOCK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
        text.len()
    );
    stream.write_all(reply.as_bytes()).await?;
    stream.shutdown().await
}

fn fail(status: u16, code: &str) -> (u16, Value) {
    (status, json!({"code": code, "message": code}))
}

fn field<'a>(body: &'a Value, k: &str) -> &'a str {
    body[k].as_str().unwrap_or_default()
}

fn random_hex() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Mints a seat value + refresh value for one device and records both.
fn mint(
    ctx: &Ctx,
    st: &mut AuthState,
    device_id: &str,
    thumb: &str,
    test_seat_key: Option<VerifyingKey>,
) -> (String, String, Value) {
    let opts = ctx.opts.lock().map(|o| o.clone()).unwrap_or_default();
    st.counter += 1;
    let mut claims = json!({
        "seat_tier": opts.seat_tier,
        "tamma_ai_enabled": opts.tamma_ai_enabled,
        "cnf": {"jkt": thumb},
        "sub": opts.subject.as_deref().unwrap_or(device_id),
        "n": st.counter,
    });
    if let Some(tid) = &opts.tenant {
        claims["tid"] = json!(tid);
    }
    if test_seat_key.is_some() {
        claims["test_seat"] = json!(true);
    }
    if let Some(email) = &opts.email {
        claims["email"] = json!(email);
    }
    let seat = ["h.", &b64e(claims.to_string().as_bytes()), ".s"].concat();
    let rot = ["rt-", &random_hex()].concat();
    st.minted_seats.push(seat.clone());
    st.minted_refresh.push(rot.clone());
    st.refresh.insert(
        rot.clone(),
        RefreshEntry {
            device_id: device_id.to_owned(),
            thumb: thumb.to_owned(),
            active: true,
            test_seat_key,
        },
    );
    ctx.ledger.allow(&seat);
    let mut meta = json!({
        "expires_at_ms": now_ms() + opts.seat_lifetime_ms,
        "seat_tier": opts.seat_tier,
        "tamma_ai_enabled": opts.tamma_ai_enabled,
        "brain_url": opts.brain_url,
    });
    if let Some(email) = &opts.email {
        meta["email"] = json!(email);
    }
    (seat, rot, meta)
}

/// The device key behind a valid key proof for `path`, bound to `secret`
/// (`ath = b64url(sha256(secret))`), whose thumbprint is `thumb` and which names `device_id`.
fn key_proof(
    req: &Request,
    path: &str,
    thumb: &str,
    device_id: &str,
    secret: &str,
) -> Option<VerifyingKey> {
    let raw: [u8; 32] = b64d(req.headers.get(DEVICE_KEY_HEADER)?)?.try_into().ok()?;
    let key = VerifyingKey::from_bytes(&raw).ok()?;
    if key_thumbprint(&key) != thumb {
        return None;
    }
    let (payload_b64, sig_b64) = req.headers.get(DPOP_HEADER)?.split_once('.')?;
    let claims: DpopClaims = serde_json::from_slice(&b64d(payload_b64)?).ok()?;
    let sig: [u8; 64] = b64d(sig_b64)?.try_into().ok()?;
    key.verify_strict(payload_b64.as_bytes(), &Signature::from_bytes(&sig))
        .ok()?;
    let fresh = now_ms().abs_diff(claims.iat_ms) <= 60_000;
    (claims.htm == "POST"
        && claims.htu == path
        && claims.device_id == device_id
        && claims.ath == access_hash(secret)
        && fresh)
        .then_some(key)
}

fn handle(ctx: &Ctx, req: &Request) -> (u16, Value) {
    if req.path == auth_paths::SIGN_IN_CONFIG {
        if req.method != "GET" {
            return fail(405, "METHOD_NOT_ALLOWED");
        }
        let Ok(st) = ctx.state.lock() else {
            return fail(500, "INTERNAL");
        };
        return match &st.issuer {
            Some(l) => (
                200,
                json!({"oidc": {"issuer": l.issuer, "client_id": l.client_id, "display_name": "your Tamma ID", "loopback": false}}),
            ),
            None => (200, json!({"oidc": null})),
        };
    }
    if req.method != "POST" {
        return fail(404, "NOT_FOUND");
    }
    let body: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(_) => return fail(400, "BAD_REQUEST"),
    };
    let Ok(mut st) = ctx.state.lock() else {
        return fail(500, "INTERNAL");
    };
    let device_id = field(&body, "device_id").to_owned();
    let thumb = field(&body, "key_thumbprint").to_owned();
    if device_id.is_empty() || thumb.is_empty() {
        return fail(400, "BAD_REQUEST");
    }
    match req.path.as_str() {
        auth_paths::DEVICE_START => {
            let allowed = ["device_id", "key_thumbprint", "label"];
            if body
                .as_object()
                .is_some_and(|o| o.keys().any(|k| !allowed.contains(&k.as_str())))
            {
                return fail(400, "BAD_REQUEST");
            }
            let opts = ctx.opts.lock().map(|o| o.clone()).unwrap_or_default();
            let code = ["dc-", &random_hex()].concat();
            let hex = random_hex().to_ascii_uppercase();
            let user_code = format!("{}-{}", &hex[..4], &hex[4..8]);
            st.labels.push(body["label"].as_str().map(str::to_owned));
            st.device_ids.push(device_id.clone());
            st.logins.insert(
                code.clone(),
                PendingLogin {
                    user_code: user_code.clone(),
                    device_id,
                    thumb,
                    decision: Decision::Pending,
                    deny_reason: None,
                    slow_down: false,
                    redeemed: false,
                },
            );
            st.order.push(code.clone());
            let uri = opts
                .verification_uri_override
                .clone()
                .unwrap_or_else(|| format!("{}/device", ctx.base));
            let complete = opts
                .verification_uri_override
                .clone()
                .unwrap_or_else(|| format!("{}/device?user_code={user_code}", ctx.base));
            (
                200,
                json!({
                    "device_code": code,
                    "user_code": user_code,
                    "verification_uri": uri,
                    "verification_uri_complete": complete,
                    "expires_in": opts.expires_in,
                    "interval": opts.interval,
                }),
            )
        }
        auth_paths::DEVICE_POLL => {
            let code = field(&body, "device_code").to_owned();
            let interval = ctx.opts.lock().map(|o| o.interval).unwrap_or(1);
            let device_revoked = st.revoked_devices.contains(&device_id);
            let (decision, deny_reason) = match st.logins.get_mut(&code) {
                Some(l) if l.device_id == device_id && l.thumb == thumb => {
                    if l.slow_down {
                        l.slow_down = false;
                        return (
                            200,
                            json!({"status": "slow_down", "interval": interval + 5}),
                        );
                    }
                    if l.decision == Decision::Approved && l.redeemed {
                        (Decision::Expired, None)
                    } else if l.decision == Decision::Approved && device_revoked {
                        l.redeemed = true;
                        (Decision::Denied, Some("device_revoked".to_owned()))
                    } else {
                        if l.decision == Decision::Approved {
                            l.redeemed = true;
                        }
                        (l.decision, l.deny_reason.clone())
                    }
                }
                _ => return fail(400, "INVALID_GRANT"),
            };
            match decision {
                Decision::Pending => (200, json!({"status": "pending"})),
                Decision::Denied => match deny_reason {
                    Some(reason) => (200, json!({"status": "denied", "reason": reason})),
                    None => (200, json!({"status": "denied"})),
                },
                Decision::Expired => (200, json!({"status": "expired"})),
                Decision::Approved => {
                    let (seat, rot, mut out) = mint(ctx, &mut st, &device_id, &thumb, None);
                    out["status"] = json!("approved");
                    out["seat_jwt"] = json!(seat);
                    out["refresh_token"] = json!(rot);
                    if out["brain_url"].is_null() {
                        if let Some(o) = out.as_object_mut() {
                            o.remove("brain_url");
                        }
                    }
                    (200, out)
                }
            }
        }
        auth_paths::TOKEN_REFRESH => {
            let presented = field(&body, "refresh_token").to_owned();
            st.presented_refresh.push(presented.clone());
            if let Some((status, code)) = st.refresh_failures.pop_front() {
                return fail(status, &code);
            }
            if req.headers.contains_key(DPOP_HEADER) {
                st.refresh_proofs += 1;
            }
            let entry = match st.refresh.get_mut(&presented) {
                Some(e) if e.device_id == device_id && e.thumb == thumb => e,
                _ => return fail(401, "INVALID_GRANT"),
            };
            // A test seat's refresh must prove the device key; the value stays unused if not.
            if let Some(k) = entry.test_seat_key {
                let ok = key_proof(
                    req,
                    auth_paths::TOKEN_REFRESH,
                    &thumb,
                    &device_id,
                    &presented,
                )
                .is_some_and(|got| got == k);
                if !ok {
                    return fail(401, "INVALID_PROOF");
                }
            }
            if !entry.active {
                // Reuse of a rotated value: revoke the whole family for this device.
                st.reuse_detected = true;
                for e in st.refresh.values_mut().filter(|e| e.device_id == device_id) {
                    e.active = false;
                }
                return fail(401, "REFRESH_REUSED");
            }
            entry.active = false;
            let key = entry.test_seat_key;
            let (seat, rot, mut out) = mint(ctx, &mut st, &device_id, &thumb, key);
            if let Some(o) = out.as_object_mut() {
                o.remove("brain_url");
            }
            out["seat_jwt"] = json!(seat);
            out["refresh_token"] = json!(rot);
            (200, out)
        }
        auth_paths::OIDC_EXCHANGE => {
            let Some(link) = st.issuer.clone() else {
                return fail(404, "NOT_FOUND");
            };
            let (user, jti) = match link.verify(field(&body, "access_token")) {
                Ok(v) => v,
                Err(_) => return fail(401, "invalid_token"),
            };
            if !st.used_jtis.insert(jti) {
                return fail(401, "token_used");
            }
            if st.revoked_devices.contains(&device_id) {
                return (200, json!({"status": "denied", "reason": "device_revoked"}));
            }
            if let Some((status, error)) = st.exchange_failures.pop_front() {
                return (status, json!({ "error": error }));
            }
            if let Some(reason) = st.exchange_denials.pop_front() {
                return (200, json!({"status": "denied", "reason": reason}));
            }
            st.labels.push(body["label"].as_str().map(str::to_owned));
            st.device_ids.push(device_id.clone());
            st.exchanged_users.push(user.id);
            let (seat, rot, mut out) = mint(ctx, &mut st, &device_id, &thumb, None);
            out["status"] = json!("approved");
            out["seat_jwt"] = json!(seat);
            out["refresh_token"] = json!(rot);
            if out["brain_url"].is_null() {
                if let Some(o) = out.as_object_mut() {
                    o.remove("brain_url");
                }
            }
            (200, out)
        }
        auth_paths::TEST_SEAT_ENROLL => {
            let code = field(&body, "enrollment_code").to_owned();
            let Some(key) = key_proof(req, auth_paths::TEST_SEAT_ENROLL, &thumb, &device_id, &code)
            else {
                return fail(401, "INVALID_PROOF");
            };
            if st.enrollment_codes.get(&code) != Some(&false) {
                return fail(400, "INVALID_GRANT");
            }
            if st.revoked_devices.contains(&device_id) {
                return (409, json!({"error": "denied", "reason": "device_revoked"}));
            }
            st.enrollment_codes.insert(code, true);
            st.device_ids.push(device_id.clone());
            let (seat, rot, mut out) = mint(ctx, &mut st, &device_id, &thumb, Some(key));
            out["status"] = json!("approved");
            out["seat_jwt"] = json!(seat);
            out["refresh_token"] = json!(rot);
            out["test_seat"] = json!(true);
            if out["brain_url"].is_null() {
                if let Some(o) = out.as_object_mut() {
                    o.remove("brain_url");
                }
            }
            (200, out)
        }
        auth_paths::TOKEN_REVOKE => {
            let presented = field(&body, "refresh_token").to_owned();
            let revoked = match st.refresh.get_mut(&presented) {
                Some(e) if e.device_id == device_id && e.thumb == thumb && e.active => {
                    e.active = false;
                    true
                }
                _ => false,
            };
            if revoked {
                st.revoked += 1;
                st.revoked_devices.insert(device_id);
            }
            (200, json!({"revoked": revoked}))
        }
        _ => fail(404, "NOT_FOUND"),
    }
}
