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
];

/// How often a quiet, healthy mirror re-checks the feed.
const PERIOD: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(300);
const FEED_PAGE: usize = 200;
const PUSH_BATCH: usize = 16;

/// Request headers that prove the Tamma account (seat + DPoP), or `None` when signed out.
pub(crate) trait HostedAuth: Send + Sync {
    fn signed_in(&self) -> bool;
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

    fn headers<'a>(
        &'a self,
        method: &'a str,
        path: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Option<Vec<(&'static str, String)>>> {
        Box::pin(async move {
            let bearer = self.0.seat_bearer().await.ok()?;
            let device = self.0.device();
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

/// Validates a hosted origin: `https://host[:port]`, or plain http to loopback (tests, local
/// development). No path, query, fragment or userinfo.
pub(crate) fn validate_origin(raw: &str) -> Option<String> {
    let u = url::Url::parse(raw.trim()).ok()?;
    let host = u.host_str()?;
    let loopback = matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1");
    let scheme_ok = u.scheme() == "https" || (u.scheme() == "http" && loopback);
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
    run: tokio::sync::Mutex<()>,
    state: Mutex<SyncState>,
    principal: Mutex<Option<String>>,
}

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
}

impl Fail {
    fn code(&self) -> String {
        match self {
            Fail::SignedOut => "LAWH.SIGNED_OUT".into(),
            Fail::Offline => "LAWH.HOSTED.OFFLINE".into(),
            Fail::Http(s, _) => format!("LAWH.HOSTED.HTTP_{s}"),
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
            run: tokio::sync::Mutex::new(()),
            state: Mutex::new(SyncState::default()),
            principal: Mutex::new(None),
        }))
    }

    /// Wakes the sync loop (a local change, a live hint, a reconnect).
    pub(crate) fn kick(&self) {
        self.kick.notify_one();
    }

    /// Remembers the Desktop principal whose personal workspace is mirrored.
    pub(crate) fn note_principal(&self, principal: &str) {
        if let Ok(mut p) = self.principal.lock() {
            if p.as_deref() != Some(principal) {
                *p = Some(principal.to_owned());
                drop(p);
                self.kick();
            }
        }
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

    /// One hosted request. `path` has no query (it is what the DPoP proof binds).
    async fn request(
        &self,
        method: &str,
        path: &str,
        query: &str,
        body: Option<&Value>,
    ) -> Result<Value, Fail> {
        let headers = self
            .auth
            .headers(method, path)
            .await
            .ok_or(Fail::SignedOut)?;
        let url = format!("{}{path}{query}", self.origin);
        let mut req = match method {
            "GET" => self.http.get(&url),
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
        let value: Value = res.json().await.unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            return Ok(value);
        }
        if status >= 500 || status == 429 {
            return Err(Fail::Offline);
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
        let body: Value = res.json().await.unwrap_or(Value::Null);
        match status {
            200..=299 => SendOutcome::Done(body),
            429 | 500..=599 => SendOutcome::Transient(format!("LAWH.HOSTED.HTTP_{status}")),
            s => SendOutcome::Rejected(s, body),
        }
    }

    /// One full pass: link, push, pull, resume gates. Returns the status afterwards.
    pub(crate) async fn run_once(&self) -> Result<(), String> {
        let _guard = self.run.lock().await;
        if !self.auth.signed_in() {
            self.set_state(|s| {
                s.online = false;
                s.last_error = Some("LAWH.SIGNED_OUT".into());
            });
            return Err("LAWH.SIGNED_OUT".into());
        }
        let Some(principal) = self.principal().await else {
            // Nothing to mirror until Desktop has used Lawh once.
            return Ok(());
        };
        let out = self.pass(&principal).await;
        match &out {
            Ok(()) => self.set_state(|s| {
                s.online = true;
                s.last_sync_at = Some(now_ms());
                s.last_error = None;
            }),
            Err(f) => {
                let code = f.code();
                self.set_state(|s| {
                    s.online = !matches!(f, Fail::Offline | Fail::SignedOut);
                    s.last_error = Some(code);
                });
            }
        }
        out.map_err(|f| f.code())
    }

    async fn pass(&self, principal: &str) -> Result<(), Fail> {
        let me = self.request("GET", "/api/me", "", None).await?;
        let remote = me["tenantId"].as_str().unwrap_or_default().to_owned();
        let account = me["account"].as_str().unwrap_or_default().to_owned();
        let content = me["contentOrigin"].as_str().and_then(validate_origin);
        let p = principal.to_owned();
        let (r, a) = (remote.clone(), account.clone());
        let link = self
            .blocking(move |l| l.hosted_link(&p, &r, &a))
            .await
            .map_err(|c| Fail::Http(0, c))?;
        self.set_state(|s| {
            s.content_origin = content;
            s.remote_tenant = Some(remote.clone());
        });
        let tenant = link.tenant_id.clone();

        // Push first, in order; stop at the first transient failure.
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
                let outcome = self.send_op(&op).await;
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
        Ok(())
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
                let origin = c["contentOrigin"].as_str().and_then(validate_origin);
                let url = c["url"].as_str().unwrap_or_default();
                if let Some(o) = origin.filter(|o| url.starts_with(&format!("{o}/"))) {
                    v["contentOrigin"] = json!(o);
                    v["contentUrl"] = json!(url);
                    v["expiresAt"] = c["expiresAt"].clone();
                }
                if let Some(w) = c["webUrl"]
                    .as_str()
                    .filter(|w| w.starts_with(&format!("{}/", self.origin)))
                {
                    v["webUrl"] = json!(w);
                }
            }
            Err(f) => {
                v["viewError"] = json!(f.code());
            }
        }
        Ok(v)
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
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.kick.notified() => {}
                () = tokio::time::sleep(wait) => {}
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
            if let (Some(remote), true) = (remote, self.auth.signed_in()) {
                if self.live_once(&remote, &shutdown).await {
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
    async fn live_once(&self, remote: &str, shutdown: &CancellationToken) -> bool {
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
        self.set_state(|s| s.live = true);
        self.kick();
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                msg = socket.next() => match msg {
                    Some(Ok(m)) if m.is_text() || m.is_binary() => self.kick(),
                    Some(Ok(_)) => {}
                    _ => break,
                },
            }
        }
        self.set_state(|s| s.live = false);
        // Reconnect sync: catch up on anything missed while the socket was down.
        self.kick();
        true
    }
}

#[cfg(test)]
#[path = "lawh_hosted_tests.rs"]
mod tests;
