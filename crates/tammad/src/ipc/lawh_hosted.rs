//! Hosted Lawh sync: mirrors the signed-in person's local Lawh workspace to hosted Lawh on
//! Tamma's Cloudflare, and brings web answers and comments back.
//!
//! Lawh is for people signed in with a Tamma account. The local catalog is the source of truth
//! ([`tamma_lawh::hosted`] holds the offline queue, the secret scanner gate and exactly-once
//! inbound application); this module is only the transport:
//!
//! * every request carries the Tamma seat (`Authorization: Bearer`) plus a DPoP proof from this
//!   device's key (`DPoP`, `X-Tamma-Device-Key`), exactly as Tamma AI requests do;
//! * one sync pass = link (`GET /api/me`) → **push** the queue in order (stop at the first
//!   transient failure) → **pull** the change feed from the stored cursor → deliver any gate
//!   resumes the pulled answers settled (`lawh-gate-<resumeId>`);
//! * passes run on every local change, on every live hint from the tenant feed socket, on
//!   (re)connect, periodically, and once right after start (so a queue left by a restart drains).
//!
//! Hosted Lawh is **opt-in** (default off): nothing is uploaded, linked or opened until the
//! signed-in account turns it on (`lawh.hosted_consent`); turning it off stops the mirror at
//! once. The person can export everything the hosted workspace holds
//! (`lawh.hosted_export`) and erase it (`lawh.hosted_delete_workspace`,
//! `lawh.hosted_delete_account`); both clear the local mirror and are recorded as
//! content-free `WORKSPACE.HOSTED.*` events.
//!
//! Nothing here logs a seat value, a proof, a handoff URL or page content.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};
use tamma_lawh::{HostedOp, Lawh, SendOutcome};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;

/// Methods served by the daemon on top of the Lawh library.
pub(crate) const HOSTED_METHODS: &[&str] = &[
    "lawh.hosted_status",
    "lawh.hosted_view",
    "lawh.hosted_open",
    "lawh.hosted_sync",
    "lawh.hosted_consent",
    "lawh.hosted_export",
    "lawh.hosted_delete_workspace",
    "lawh.hosted_delete_account",
];

/// Methods allowed while hosted Lawh is off for a signed-in account: the status, the opt-in
/// itself, and the data rights (export and erasure work whatever the current choice).
pub(crate) const CONSENT_EXEMPT: &[&str] = &[
    "lawh.hosted_status",
    "lawh.hosted_consent",
    "lawh.hosted_export",
    "lawh.hosted_delete_workspace",
    "lawh.hosted_delete_account",
];

/// Largest export read (96 MiB of files, base64-encoded, plus the JSON around them).
pub(crate) const MAX_EXPORT_BYTES: usize = 160 * 1024 * 1024;

/// The key consent is stored under: a SHA-256 of the account's stable subject (the subject
/// itself is never stored).
pub(crate) fn account_key_for(subject: &str) -> String {
    use sha2::Digest;
    hex::encode(&sha2::Sha256::digest(format!("tamma-lawh-consent\0{subject}").as_bytes())[..20])
}

/// How often a quiet, healthy mirror re-checks the feed.
const PERIOD: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(300);
const FEED_PAGE: usize = 200;
const PUSH_BATCH: usize = 16;
/// Largest hosted response body read (a feed page of 200 events with 4000-character comments
/// is well under 1 MiB). Anything larger is refused before it is parsed.
pub(crate) const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// How often an open live socket re-checks that the account and workspace still match.
const LIVE_CHECK: Duration = Duration::from_secs(10);

/// Request headers that prove the Tamma account (seat + DPoP), or `None` when signed out.
pub(crate) trait HostedAuth: Send + Sync {
    fn signed_in(&self) -> bool;
    /// [`account_key_for`] of the signed-in account, or `None` (signed out, or a session
    /// without a stable subject: hosted Lawh stays off).
    fn account_key(&self) -> Option<String>;
    fn headers<'a>(
        &'a self,
        method: &'a str,
        path: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Option<Vec<(&'static str, String)>>>;
}

/// The production seat: the Tamma AI sign-in and this device's DPoP key.
pub(crate) struct BrainAuth(pub Arc<tamma_brain_client::BrainService>);

impl std::fmt::Debug for BrainAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BrainAuth")
    }
}

impl HostedAuth for BrainAuth {
    fn signed_in(&self) -> bool {
        self.0.is_signed_in()
    }

    fn account_key(&self) -> Option<String> {
        self.0.signed_in_identity().map(|s| account_key_for(&s))
    }

    fn headers<'a>(
        &'a self,
        method: &'a str,
        path: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Option<Vec<(&'static str, String)>>> {
        Box::pin(async move {
            let bearer = self.0.seat_bearer().await.ok()?;
            let device = self.0.device().ok()?;
            let now = u64::try_from(now_ms()).unwrap_or(0);
            let proof = device
                .sign_dpop(method, path, bearer.as_str(), now, None)
                .ok()?;
            Some(vec![
                ("authorization", format!("Bearer {}", bearer.as_str())),
                ("dpop", proof),
                ("x-tamma-device-key", device.public_key_b64()),
            ])
        })
    }
}

fn now_ms() -> i64 {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// Plain http (to loopback only) is a development and test convenience: debug builds, or a
/// release build started with `TAMMA_LAWH_DEV_LOOPBACK=1`. Release builds are https-only.
pub(crate) fn loopback_http_allowed() -> bool {
    cfg!(debug_assertions) || std::env::var("TAMMA_LAWH_DEV_LOOPBACK").is_ok_and(|v| v == "1")
}

/// Validates a hosted origin: `https://host[:port]`, or plain http to loopback when
/// [`loopback_http_allowed`]. No path, query, fragment or userinfo.
pub(crate) fn validate_origin(raw: &str) -> Option<String> {
    validate_origin_with(raw, loopback_http_allowed())
}

/// [`validate_origin`] with the loopback-http allowance given explicitly.
pub(crate) fn validate_origin_with(raw: &str, allow_loopback_http: bool) -> Option<String> {
    let u = url::Url::parse(raw.trim()).ok()?;
    let host = u.host_str()?;
    let loopback = matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1");
    let scheme_ok =
        u.scheme() == "https" || (u.scheme() == "http" && loopback && allow_loopback_http);
    if !scheme_ok
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || (u.path() != "/" && !u.path().is_empty())
    {
        return None;
    }
    Some(u.origin().ascii_serialization())
}

/// The configured hosted app origin: `TAMMA_LAWH_URL` at run time, else the build's
/// `TAMMA_LAWH_URL`, else none (hosted Lawh off; local Lawh still works when signed in).
pub(crate) fn configured_origin() -> Option<String> {
    std::env::var("TAMMA_LAWH_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| option_env!("TAMMA_LAWH_URL").map(str::to_owned))
        .and_then(|v| validate_origin(&v))
}

#[derive(Debug, Default, Clone)]
struct SyncState {
    online: bool,
    live: bool,
    /// The account key when last checked: sign-in, sign-out and a direct switch from one
    /// account to another are all edges.
    account_key: Option<String>,
    last_sync_at: Option<i64>,
    last_error: Option<String>,
    content_origin: Option<String>,
    remote_tenant: Option<String>,
}

/// The hosted Lawh transport for one daemon.
pub struct HostedSync {
    origin: String,
    http: reqwest::Client,
    lawh: Arc<Lawh>,
    auth: Arc<dyn HostedAuth>,
    workflows: Option<Arc<tamma_workflows::Workflows>>,
    kick: tokio::sync::Notify,
    /// Closes the open live socket (sign-out, account or workspace switch).
    live_stop: tokio::sync::Notify,
    run: tokio::sync::Mutex<()>,
    /// Bumped by opt-out and erasure: a pass started before it stops at its next step and never
    /// sends, links or pulls again.
    epoch: std::sync::atomic::AtomicU64,
    state: Mutex<SyncState>,
    principal: Mutex<Option<String>>,
    /// Called when a pass succeeds after none did ([`Self::on_online`]).
    on_online: Mutex<Option<OnOnline>>,
}

/// What hosted Lawh calls once it is online again.
type OnOnline = Arc<dyn Fn() + Send + Sync>;

impl std::fmt::Debug for HostedSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostedSync")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

/// Why a hosted request produced nothing usable.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fail {
    SignedOut,
    Offline,
    Http(u16, String),
    /// The response body was larger than [`MAX_RESPONSE_BYTES`].
    TooLarge,
    /// The pull worked but the queue could not be pushed (code of the transient failure): the
    /// pass still counts as failed so the loop backs off and retries.
    PushStalled(String),
    /// The account has not turned hosted Lawh on: nothing is sent.
    NotEnabled,
}

impl Fail {
    fn code(&self) -> String {
        match self {
            Fail::SignedOut => "LAWH.SIGNED_OUT".into(),
            Fail::Offline => "LAWH.HOSTED.OFFLINE".into(),
            Fail::Http(s, _) => format!("LAWH.HOSTED.HTTP_{s}"),
            Fail::TooLarge => "LAWH.HOSTED.RESPONSE_TOO_LARGE".into(),
            Fail::PushStalled(code) => code.clone(),
            Fail::NotEnabled => "LAWH.NOT_ENABLED".into(),
        }
    }
}

/// Reads a response body up to `cap` bytes (`None` when it is larger), never buffering more
/// than `cap` plus one chunk.
async fn read_capped(mut res: reqwest::Response, cap: usize) -> Result<Vec<u8>, Fail> {
    if res
        .content_length()
        .is_some_and(|n| usize::try_from(n).map_or(true, |n| n > cap))
    {
        return Err(Fail::TooLarge);
    }
    let mut out = Vec::new();
    loop {
        match res.chunk().await {
            Ok(Some(chunk)) => {
                if out.len() + chunk.len() > cap {
                    return Err(Fail::TooLarge);
                }
                out.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(out),
            Err(_) => return Err(Fail::Offline),
        }
    }
}

impl HostedSync {
    pub(crate) fn new(
        origin: String,
        lawh: Arc<Lawh>,
        auth: Arc<dyn HostedAuth>,
        workflows: Option<Arc<tamma_workflows::Workflows>>,
    ) -> Option<Arc<HostedSync>> {
        let origin = validate_origin(&origin)?;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("tamma-desktop/", env!("CARGO_PKG_VERSION")))
            .build()
            .ok()?;
        Some(Arc::new(HostedSync {
            origin,
            http,
            lawh,
            auth,
            workflows,
            kick: tokio::sync::Notify::new(),
            live_stop: tokio::sync::Notify::new(),
            run: tokio::sync::Mutex::new(()),
            epoch: std::sync::atomic::AtomicU64::new(0),
            state: Mutex::new(SyncState::default()),
            principal: Mutex::new(None),
            on_online: Mutex::new(None),
        }))
    }

    /// Calls `f` each time a pass succeeds after none did (at start, or after being offline).
    pub(crate) fn on_online(&self, f: OnOnline) {
        if let Ok(mut on) = self.on_online.lock() {
            *on = Some(f);
        }
    }

    /// Wakes the sync loop (a local change, a live hint, a reconnect).
    pub(crate) fn kick(&self) {
        self.kick.notify_one();
    }

    /// Remembers the Desktop principal whose personal workspace is mirrored.
    pub(crate) fn note_principal(&self, principal: &str) {
        if let Ok(mut p) = self.principal.lock() {
            if p.as_deref() != Some(principal) {
                let switched = p.is_some();
                *p = Some(principal.to_owned());
                drop(p);
                if switched {
                    self.forget_workspace();
                }
                self.kick();
            }
        }
    }

    /// The Tamma account changed (sign-in, sign-out or another account): close the live socket
    /// and forget the hosted workspace right away; the next pass links again if signed in.
    pub(crate) fn account_changed(&self) {
        let now = self.current_account();
        self.fence();
        self.forget_workspace();
        self.set_state(|s| s.account_key = now);
        self.kick();
    }

    /// Like [`Self::account_changed`], but only when the account changed: signed in, signed
    /// out, or another account (cheap to call on every sign-in poll).
    pub(crate) fn check_account(&self) {
        if self.snapshot().account_key != self.current_account() {
            self.account_changed();
        }
    }

    /// The signed-in account's key, `None` when signed out.
    fn current_account(&self) -> Option<String> {
        if self.auth.signed_in() {
            self.auth.account_key()
        } else {
            None
        }
    }

    /// Stops every pass in flight at its next step (opt-out, erasure, account switch).
    fn fence(&self) {
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether a pass started at `epoch` for `account` may still talk to the server: nothing
    /// fenced it, the same account is signed in, and it still has hosted Lawh on.
    async fn still_on(&self, epoch: u64, account: &str) -> bool {
        self.epoch.load(std::sync::atomic::Ordering::SeqCst) == epoch
            && self.current_account().as_deref() == Some(account)
            && self.opted_in().await
    }

    fn forget_workspace(&self) {
        self.set_state(|s| {
            s.remote_tenant = None;
            s.content_origin = None;
            s.live = false;
            s.online = false;
        });
        self.live_stop.notify_waiters();
    }

    fn set_state(&self, f: impl FnOnce(&mut SyncState)) {
        if let Ok(mut s) = self.state.lock() {
            f(&mut s);
        }
    }

    fn snapshot(&self) -> SyncState {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Lawh) -> tamma_lawh::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        let lawh = self.lawh.clone();
        match tokio::task::spawn_blocking(move || f(&lawh)).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(e.code.to_owned()),
            Err(_) => Err("LAWH.HOSTED.TASK".into()),
        }
    }

    async fn principal(&self) -> Option<String> {
        if let Some(p) = self.principal.lock().ok().and_then(|p| p.clone()) {
            return Some(p);
        }
        let links = self.blocking(|l| l.hosted_links()).await.ok()?;
        links.into_iter().next().map(|l| l.principal)
    }

    /// Whether the signed-in account turned hosted Lawh on.
    pub(crate) async fn opted_in(&self) -> bool {
        let Some(key) = self.auth.account_key() else {
            return false;
        };
        self.blocking(move |l| l.hosted_consent(&key))
            .await
            .unwrap_or(false)
    }

    /// `lawh.hosted_consent {enabled}`: records the account's choice. On starts the mirror;
    /// off stops it at once (the live socket closes, nothing more is sent).
    pub(crate) async fn set_consent(&self, principal: &str, p: &Value) -> Result<Value, String> {
        let enabled = p["enabled"].as_bool().ok_or("LAWH.INVALID")?;
        let key = self.auth.account_key().ok_or("LAWH.SIGNED_OUT")?;
        let who = principal.to_owned();
        self.blocking(move |l| l.set_hosted_consent(&who, &key, enabled))
            .await?;
        if enabled {
            self.kick();
        } else {
            self.stop_mirror().await;
        }
        Ok(self.status(principal).await)
    }

    /// Off: fences every pass in flight, closes the live socket and waits for a running pass
    /// to stop, so nothing is sent, linked or pulled after this returns.
    async fn stop_mirror(&self) {
        self.fence();
        self.forget_workspace();
        let _guard = self.run.lock().await;
        self.forget_workspace();
        self.set_state(|s| {
            s.online = false;
            s.last_error = Some(Fail::NotEnabled.code());
        });
    }

    /// The hosted workspace export and erasure act on: the linked one, else the account's
    /// own (`/api/me`).
    async fn data_rights_tenant(&self, principal: &str) -> Result<String, String> {
        let who = principal.to_owned();
        if let Some(link) = self.blocking(move |l| l.hosted_link_for(&who)).await? {
            return Ok(link.remote_tenant);
        }
        // `provision=0`: asking about data never creates a hosted workspace for it.
        let me = match self.request("GET", "/api/me", "?provision=0", None).await {
            Ok(v) => v,
            Err(Fail::Http(404, _)) => return Err(NO_HOSTED_DATA.into()),
            Err(f) => return Err(f.code()),
        };
        me["tenantId"]
            .as_str()
            .filter(|t| !t.is_empty() && t.len() <= 64)
            .map(str::to_owned)
            .ok_or_else(|| "LAWH.HOSTED.BAD_RESPONSE".to_owned())
    }

    /// `lawh.hosted_export {dir?}`: everything the hosted workspace holds (pages, every version's
    /// files, decisions, answers, comments, members, the feed and the audit trail) saved as one
    /// JSON file (owner-only permissions) in `dir` or the Downloads folder. Returns its path.
    pub(crate) async fn export(
        &self,
        principal: &str,
        p: &Value,
        fallback_dir: &std::path::Path,
    ) -> Result<Value, String> {
        let remote = self.data_rights_tenant(principal).await?;
        let data = self
            .request_capped(
                "GET",
                &format!("/api/t/{remote}/export"),
                "",
                None,
                MAX_EXPORT_BYTES,
            )
            .await
            .map_err(|f| f.code())?;
        if data["format"] != "tamma-lawh-export/v1" {
            return Err("LAWH.HOSTED.BAD_RESPONSE".into());
        }
        let pages = data["pages"].as_array().map_or(0, Vec::len);
        let dir = match p["dir"].as_str() {
            Some(d) if std::path::Path::new(d).is_absolute() => std::path::PathBuf::from(d),
            Some(_) => return Err("LAWH.INVALID".into()),
            None => export_dir(fallback_dir),
        };
        let bytes = serde_json::to_vec_pretty(&data).map_err(|_| "LAWH.HOSTED.BAD_RESPONSE")?;
        let size = bytes.len();
        let stamp = now_ms();
        let path = tokio::task::spawn_blocking(move || write_export(&dir, stamp, &bytes))
            .await
            .map_err(|_| "LAWH.HOSTED.TASK")?
            .map_err(|_| "LAWH.EXPORT.WRITE_FAILED")?;
        let who = principal.to_owned();
        let (n, b) = (
            u64::try_from(pages).unwrap_or(0),
            u64::try_from(size).unwrap_or(0),
        );
        self.blocking(move |l| l.hosted_record_export(&who, n, b))
            .await?;
        Ok(json!({"path": path.display().to_string(), "pages": pages, "bytes": size}))
    }

    /// `lawh.hosted_delete_workspace` / `lawh.hosted_delete_account`: hard-deletes the hosted
    /// workspace (or the person's data in it) on the server, then clears the local mirror
    /// (link, offline queue, hosted state) and turns hosted Lawh off.
    pub(crate) async fn erase(&self, principal: &str, scope: &str) -> Result<Value, String> {
        let key = self.auth.account_key().ok_or("LAWH.SIGNED_OUT")?;
        // Off first, and wait for any pass in flight: nothing can send (and so re-create the
        // workspace) or link again between the server's erasure and the local one.
        let (who, k) = (principal.to_owned(), key.clone());
        self.blocking(move |l| l.set_hosted_consent(&who, &k, false))
            .await?;
        self.stop_mirror().await;
        let _guard = self.run.lock().await;
        let out = match self.data_rights_tenant(principal).await {
            Ok(remote) => {
                let path = match scope {
                    "workspace" => format!("/api/t/{remote}"),
                    _ => format!("/api/t/{remote}/account"),
                };
                match self.request("DELETE", &path, "", None).await {
                    Ok(out) if out["erased"] == true => out,
                    Ok(_) => return Err("LAWH.HOSTED.BAD_RESPONSE".into()),
                    // Already gone on the server: only this computer's copy is left to clear.
                    Err(Fail::Http(404, _)) => json!({"erased": true, "counts": {}}),
                    Err(f) => return Err(f.code()),
                }
            }
            Err(code) if code == NO_HOSTED_DATA => json!({"erased": true, "counts": {}}),
            Err(code) => return Err(code),
        };
        let who = principal.to_owned();
        let scope_owned = scope.to_owned();
        let counts = out["counts"].clone();
        let local = self
            .blocking(move |l| l.hosted_forget(&who, &key, &scope_owned, &counts))
            .await?;
        self.forget_workspace();
        self.set_state(|s| s.last_error = Some(Fail::NotEnabled.code()));
        Ok(json!({
            "erased": true, "scope": scope, "counts": out["counts"], "blobsDeleted": out["blobsDeleted"],
            "blobsPending": out["blobsPending"], "localQueued": local["localQueued"], "optedIn": false,
        }))
    }

    /// One hosted request. `path` has no query (it is what the DPoP proof binds).
    async fn request(
        &self,
        method: &str,
        path: &str,
        query: &str,
        body: Option<&Value>,
    ) -> Result<Value, Fail> {
        self.request_capped(method, path, query, body, MAX_RESPONSE_BYTES)
            .await
    }

    async fn request_capped(
        &self,
        method: &str,
        path: &str,
        query: &str,
        body: Option<&Value>,
        cap: usize,
    ) -> Result<Value, Fail> {
        let headers = self
            .auth
            .headers(method, path)
            .await
            .ok_or(Fail::SignedOut)?;
        let url = format!("{}{path}{query}", self.origin);
        let mut req = match method {
            "GET" => self.http.get(&url),
            "DELETE" => self.http.delete(&url),
            _ => self.http.post(&url),
        };
        for (k, v) in headers {
            req = req.header(k, v);
        }
        if let Some(b) = body {
            req = req.json(b);
        }
        let res = req.send().await.map_err(|_| Fail::Offline)?;
        let status = res.status().as_u16();
        if status >= 500 || status == 429 {
            return Err(Fail::Offline);
        }
        let bytes = read_capped(res, cap).await?;
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            return Ok(value);
        }
        Err(Fail::Http(status, value.to_string()))
    }

    async fn send_op(&self, op: &HostedOp) -> SendOutcome {
        let headers = match self.auth.headers(op.method, &op.path).await {
            Some(h) => h,
            None => return SendOutcome::Transient("LAWH.SIGNED_OUT".into()),
        };
        let mut req = self
            .http
            .post(format!("{}{}", self.origin, op.path))
            .json(&op.body);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let res = match req.send().await {
            Ok(r) => r,
            Err(_) => return SendOutcome::Transient("LAWH.HOSTED.OFFLINE".into()),
        };
        let status = res.status().as_u16();
        if matches!(status, 429 | 500..=599) {
            return SendOutcome::Transient(format!("LAWH.HOSTED.HTTP_{status}"));
        }
        let body: Value = match read_capped(res, MAX_RESPONSE_BYTES).await {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            // Kept queued: the idempotency key makes the retry a replay.
            Err(f) => return SendOutcome::Transient(f.code()),
        };
        match status {
            200..=299 => SendOutcome::Done(body),
            429 | 500..=599 => SendOutcome::Transient(format!("LAWH.HOSTED.HTTP_{status}")),
            s => SendOutcome::Rejected(s, body),
        }
    }

    /// One full pass: link, push, pull, resume gates. Returns the status afterwards.
    pub(crate) async fn run_once(&self) -> Result<(), String> {
        let _guard = self.run.lock().await;
        self.check_account();
        let epoch = self.epoch.load(std::sync::atomic::Ordering::SeqCst);
        let Some(account) = self.current_account() else {
            if self.snapshot().remote_tenant.is_some() {
                self.forget_workspace();
            }
            self.set_state(|s| {
                s.online = false;
                s.last_error = Some("LAWH.SIGNED_OUT".into());
            });
            return Err("LAWH.SIGNED_OUT".into());
        };
        if !self.opted_in().await {
            // Off (the default): no link, no upload, no feed, no socket.
            if self.snapshot().remote_tenant.is_some() {
                self.forget_workspace();
            }
            self.set_state(|s| {
                s.online = false;
                s.last_error = Some(Fail::NotEnabled.code());
            });
            return Err(Fail::NotEnabled.code());
        }
        let Some(principal) = self.principal().await else {
            // Nothing to mirror until Desktop has used Lawh once.
            return Ok(());
        };
        let out = self.pass(&principal, epoch, &account).await;
        match &out {
            Ok(()) => {
                let was_online = self.snapshot().online;
                self.set_state(|s| {
                    s.online = true;
                    s.last_sync_at = Some(now_ms());
                    s.last_error = None;
                });
                let on_online = self.on_online.lock().ok().and_then(|on| on.clone());
                if let (false, Some(f)) = (was_online, on_online) {
                    f();
                }
            }
            Err(f) => {
                let code = f.code();
                if matches!(f, Fail::SignedOut | Fail::NotEnabled) {
                    self.forget_workspace();
                }
                self.set_state(|s| {
                    s.online = !matches!(f, Fail::Offline | Fail::SignedOut)
                        && !matches!(f, Fail::PushStalled(c) if c == "LAWH.HOSTED.OFFLINE" || c == "LAWH.SIGNED_OUT");
                    s.last_error = Some(code);
                });
            }
        }
        out.map_err(|f| f.code())
    }

    /// One pass for `account`, started at `epoch`. Before every step that talks to the server
    /// or links (the link, each send, each pull) it checks [`Self::still_on`]: an opt-out,
    /// erasure or account switch meanwhile ends it with [`Fail::NotEnabled`].
    async fn pass(&self, principal: &str, epoch: u64, account_key: &str) -> Result<(), Fail> {
        if !self.still_on(epoch, account_key).await {
            return Err(Fail::NotEnabled);
        }
        let me = self.request("GET", "/api/me", "", None).await?;
        let remote = me["tenantId"].as_str().unwrap_or_default().to_owned();
        let account = me["account"].as_str().unwrap_or_default().to_owned();
        // The content origin is a different origin from the app (the page runs there, sandboxed).
        let content = me["contentOrigin"]
            .as_str()
            .and_then(validate_origin)
            .filter(|c| *c != self.origin);
        if !self.still_on(epoch, account_key).await {
            return Err(Fail::NotEnabled);
        }
        let p = principal.to_owned();
        let (r, a) = (remote.clone(), account.clone());
        let link = self
            .blocking(move |l| l.hosted_link(&p, &r, &a))
            .await
            .map_err(|c| Fail::Http(0, c))?;
        if !self.still_on(epoch, account_key).await {
            return Err(Fail::NotEnabled);
        }
        let previous = self.snapshot().remote_tenant;
        if previous.is_some_and(|p| p != remote) {
            // Another hosted workspace (account switch): drop the old live socket.
            self.live_stop.notify_waiters();
        }
        self.set_state(|s| {
            s.content_origin = content;
            s.remote_tenant = Some(remote.clone());
        });
        let tenant = link.tenant_id.clone();

        // Push first, in order; stop at the first transient failure (remembered: the pull still
        // runs, but the pass fails so the loop backs off).
        let mut stalled: Option<String> = None;
        'push: loop {
            let t = tenant.clone();
            let ops = self
                .blocking(move |l| l.hosted_next_ops(&t, PUSH_BATCH))
                .await
                .map_err(|c| Fail::Http(0, c))?;
            if ops.is_empty() {
                break;
            }
            for op in ops {
                if !self.still_on(epoch, account_key).await {
                    return Err(Fail::NotEnabled);
                }
                let outcome = self.send_op(&op).await;
                if let SendOutcome::Transient(code) = &outcome {
                    stalled = Some(code.clone());
                }
                let t = tenant.clone();
                let o = op.clone();
                let go_on = self
                    .blocking(move |l| l.hosted_sent(&t, &o, &outcome))
                    .await
                    .map_err(|c| Fail::Http(0, c))?;
                if !go_on {
                    break 'push;
                }
            }
        }

        // Then pull the feed from the stored cursor.
        loop {
            let t = tenant.clone();
            let cursor = self
                .blocking(move |l| {
                    Ok(l.hosted_links()?
                        .into_iter()
                        .find(|x| x.tenant_id == t)
                        .map_or(0, |x| x.cursor))
                })
                .await
                .map_err(|c| Fail::Http(0, c))?;
            if !self.still_on(epoch, account_key).await {
                return Err(Fail::NotEnabled);
            }
            let path = format!("/api/t/{remote}/events");
            let page = self
                .request(
                    "GET",
                    &path,
                    &format!("?after={cursor}&limit={FEED_PAGE}"),
                    None,
                )
                .await?;
            let events = page["events"].as_array().cloned().unwrap_or_default();
            let more = page["more"].as_bool().unwrap_or(false);
            if !events.is_empty() {
                if !self.still_on(epoch, account_key).await {
                    return Err(Fail::NotEnabled);
                }
                let t = tenant.clone();
                self.blocking(move |l| l.hosted_apply(&t, &events))
                    .await
                    .map_err(|c| Fail::Http(0, c))?;
            }
            if !more || page["events"].as_array().is_none_or(Vec::is_empty) {
                break;
            }
        }

        // Web answers that settled a gate resume it now (idempotent command ids).
        let lawh = self.lawh.clone();
        let workflows = self.workflows.clone();
        let _ = tokio::task::spawn_blocking(move || {
            super::lawh::drain_gates(&lawh, workflows.as_ref())
        })
        .await;
        match stalled {
            Some(code) => Err(Fail::PushStalled(code)),
            None => Ok(()),
        }
    }

    /// `lawh.hosted_status`.
    pub(crate) async fn status(&self, principal: &str) -> Value {
        let p = principal.to_owned();
        let mut v = self
            .blocking(move |l| l.hosted_status(&p))
            .await
            .unwrap_or_else(|_| json!({"linked": false}));
        let s = self.snapshot();
        v["configured"] = json!(true);
        v["signedIn"] = json!(self.auth.signed_in());
        v["optedIn"] = json!(self.opted_in().await);
        v["online"] = json!(s.online);
        v["live"] = json!(s.live);
        v["appOrigin"] = json!(self.origin);
        if let Some(c) = s.content_origin {
            v["contentOrigin"] = json!(c);
        }
        if let Some(t) = s.last_sync_at {
            v["lastSyncAt"] = json!(t);
        }
        if let Some(e) = s.last_error {
            v["syncError"] = json!(e);
        }
        v
    }

    /// `lawh.hosted_view`: the page's hosted state plus, when the hosted copy exists, a
    /// short-lived signed content URL on the hosted content origin for the in-app frame.
    pub(crate) async fn view(&self, principal: &str, p: &Value) -> Result<Value, String> {
        let page = p["page"].as_str().ok_or("LAWH.INVALID")?.to_owned();
        let project = p["project"].as_str().map(str::to_owned);
        let workspace = p["workspace"].as_str().map(str::to_owned);
        let who = principal.to_owned();
        let mut v = self
            .blocking(move |l| l.hosted_page(&who, workspace.as_deref(), project.as_deref(), &page))
            .await?;
        let s = self.snapshot();
        v["signedIn"] = json!(self.auth.signed_in());
        v["online"] = json!(s.online);
        let (Some(remote), true) = (
            v["remoteTenant"].as_str().map(str::to_owned),
            v["onHosted"].as_bool() == Some(true),
        ) else {
            return Ok(v);
        };
        let path = format!(
            "/api/t/{remote}/p/{}/pages/{}/content-url",
            v["project"].as_str().unwrap_or_default(),
            v["page"].as_str().unwrap_or_default()
        );
        match self.request("POST", &path, "", Some(&json!({}))).await {
            Ok(c) => {
                if let Some((o, url)) = self.content_url(&c) {
                    v["contentOrigin"] = json!(o);
                    v["contentUrl"] = json!(url);
                    v["expiresAt"] = c["expiresAt"].clone();
                }
                if let Some(w) = c["webUrl"]
                    .as_str()
                    .and_then(|w| url::Url::parse(w).ok())
                    .filter(|w| w.origin().ascii_serialization() == self.origin)
                {
                    v["webUrl"] = json!(w.as_str());
                }
            }
            Err(f) => {
                v["viewError"] = json!(f.code());
            }
        }
        Ok(v)
    }

    /// The signed frame URL of a `content-url` answer, only when it parses, sits exactly on the
    /// reported content origin, and that origin is not the app origin.
    fn content_url(&self, c: &Value) -> Option<(String, String)> {
        let o = c["contentOrigin"].as_str().and_then(validate_origin)?;
        if o == self.origin {
            return None;
        }
        let url = url::Url::parse(c["url"].as_str()?).ok()?;
        if url.origin().ascii_serialization() != o
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        Some((o, url.into()))
    }

    /// `lawh.hosted_open`: a one-time browser sign-in link (Tamma account → hosted Lawh
    /// session cookie) that lands on the page, or on the inbox. Returned to Desktop only.
    pub(crate) async fn open(&self, principal: &str, p: &Value) -> Result<Value, String> {
        let s = self.snapshot();
        let remote = match s.remote_tenant {
            Some(r) => r,
            None => {
                self.run_once().await?;
                self.snapshot()
                    .remote_tenant
                    .ok_or("LAWH.HOSTED.NOT_LINKED")?
            }
        };
        let mut next = format!("/t/{remote}/inbox");
        if let Some(page) = p["page"].as_str() {
            let who = principal.to_owned();
            let page = page.to_owned();
            let project = p["project"].as_str().map(str::to_owned);
            let v = self
                .blocking(move |l| l.hosted_page(&who, None, project.as_deref(), &page))
                .await?;
            if v["onHosted"] == true {
                next = format!(
                    "/t/{remote}/p/{}/pages/{}",
                    v["project"].as_str().unwrap_or_default(),
                    v["page"].as_str().unwrap_or_default()
                );
            }
        }
        let out = self
            .request(
                "POST",
                &format!("/api/t/{remote}/handoff"),
                "",
                Some(&json!({"next": next})),
            )
            .await
            .map_err(|f| f.code())?;
        let url = out["url"].as_str().unwrap_or_default();
        if !url.starts_with(&format!("{}/auth/handoff?code=", self.origin)) {
            return Err("LAWH.HOSTED.BAD_RESPONSE".into());
        }
        Ok(json!({"url": url, "expiresAt": out["expiresAt"]}))
    }

    /// Starts the sync loop and the live feed socket.
    pub(crate) fn start(self: &Arc<Self>, shutdown: CancellationToken) {
        let me = self.clone();
        let stop = shutdown.clone();
        tokio::spawn(async move { me.sync_loop(stop).await });
        let me = self.clone();
        tokio::spawn(async move { me.live_loop(shutdown).await });
    }

    async fn sync_loop(self: Arc<Self>, shutdown: CancellationToken) {
        // First pass soon after start: a queue left by the last run drains right away.
        let mut wait = Duration::from_secs(2);
        let mut backoff = Duration::from_secs(5);
        loop {
            // Off (signed out, or hosted Lawh not turned on): no timer at all. The loop sleeps
            // until a kick (sign-in, the opt-in, a local change) and then re-checks.
            let active = self.auth.signed_in() && self.opted_in().await;
            if active {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = self.kick.notified() => {}
                    () = tokio::time::sleep(wait) => {}
                }
            } else {
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = self.kick.notified() => {}
                }
                if !(self.auth.signed_in() && self.opted_in().await) {
                    // Still off: record it without any network call, and keep waiting.
                    let _ = self.run_once().await;
                    wait = Duration::from_secs(2);
                    continue;
                }
            }
            match self.run_once().await {
                Ok(()) => {
                    backoff = Duration::from_secs(5);
                    wait = PERIOD;
                }
                Err(_) => {
                    wait = backoff;
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
            }
        }
    }

    /// Holds the tenant feed socket open while signed in and linked; every message is a
    /// content-free hint that triggers a pass, and every (re)connect triggers one too.
    async fn live_loop(self: Arc<Self>, shutdown: CancellationToken) {
        let mut backoff = Duration::from_secs(5);
        loop {
            let remote = self.snapshot().remote_tenant;
            let account = self.current_account();
            if let (Some(remote), Some(account)) = (remote, account) {
                if self.opted_in().await && self.live_once(&remote, &account, &shutdown).await {
                    backoff = Duration::from_secs(5);
                }
                if shutdown.is_cancelled() {
                    return;
                }
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    /// One socket session; `true` when it connected.
    async fn live_once(&self, remote: &str, account: &str, shutdown: &CancellationToken) -> bool {
        // Registered before connecting, so a sign-out at any point of the session closes it.
        let stopped = self.live_stop.notified();
        tokio::pin!(stopped);
        stopped.as_mut().enable();
        let path = format!("/api/t/{remote}/live");
        let Some(headers) = self.auth.headers("GET", &path).await else {
            return false;
        };
        let ws_origin = self
            .origin
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        let Ok(mut req) = format!("{ws_origin}{path}").into_client_request() else {
            return false;
        };
        for (k, v) in headers {
            if let Ok(value) = v.parse() {
                req.headers_mut().insert(k, value);
            }
        }
        let connected = tokio::time::timeout(
            Duration::from_secs(20),
            tokio_tungstenite::connect_async(req),
        )
        .await;
        let Ok(Ok((mut socket, _))) = connected else {
            return false;
        };
        if !self.live_allowed(remote, account).await {
            let _ = socket.close(None).await;
            return true;
        }
        self.set_state(|s| s.live = true);
        self.kick();
        let mut check = tokio::time::interval(LIVE_CHECK);
        check.tick().await;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                // Sign-out, account or workspace switch: close now.
                () = &mut stopped => break,
                _ = check.tick() => {
                    if !self.live_allowed(remote, account).await {
                        break;
                    }
                }
                msg = socket.next() => match msg {
                    Some(Ok(m)) if m.is_text() || m.is_binary() => self.kick(),
                    Some(Ok(_)) => {}
                    _ => break,
                },
            }
        }
        let _ = socket.close(None).await;
        self.set_state(|s| s.live = false);
        // Reconnect sync: catch up on anything missed while the socket was down.
        self.kick();
        true
    }
}

impl HostedSync {
    /// The live socket stays open only for the same account, still opted in, on the same
    /// hosted workspace.
    async fn live_allowed(&self, remote: &str, account: &str) -> bool {
        self.current_account().as_deref() == Some(account)
            && self.snapshot().remote_tenant.as_deref() == Some(remote)
            && self.opted_in().await
    }
}

/// Error code when the account has no hosted workspace (never opted in, or already erased).
pub(crate) const NO_HOSTED_DATA: &str = "LAWH.HOSTED.NO_DATA";

/// Saves an export as `tamma-lawh-export-<ms>.json` in `dir`, never replacing a file: a name
/// already taken (two exports in the same millisecond) gets a `-2`, `-3`… suffix.
fn write_export(
    dir: &std::path::Path,
    stamp_ms: i64,
    bytes: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    for n in 1..=50u32 {
        let name = if n == 1 {
            format!("tamma-lawh-export-{stamp_ms}.json")
        } else {
            format!("tamma-lawh-export-{stamp_ms}-{n}.json")
        };
        let path = dir.join(name);
        match write_private(&path, bytes) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists))
}

/// The Downloads folder when there is one, else `fallback` (the daemon's state folder).
fn export_dir(fallback: &std::path::Path) -> std::path::PathBuf {
    std::env::var_os("HOME")
        .map(|h| std::path::PathBuf::from(h).join("Downloads"))
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| fallback.to_path_buf())
}

/// Writes a new file readable by its owner only (never replaces an existing one).
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

#[cfg(test)]
#[path = "lawh_hosted_tests.rs"]
mod tests;
