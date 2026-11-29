//! `BrainService`: the daemon-facing facade (`brain.*` IPC).
//!
//! Mode invariant: while Tamma AI is **OFF** (the default) no method here opens a network
//! connection. Every networked method checks the local switch first and fails with
//! `ENTITLEMENT.TAMMA_AI_REQUIRED` before building a request.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize as _;

use crate::client::{build_http, validate_brain_url, HttpSettings, RemoteWorkflowBrain};
use crate::device::{unverified_seat_tier, DeviceIdentity, SessionStore};
use crate::driver::{ExactCallExecutor, RemoteRunDriver, RetryPolicy, RunOutcome};
use crate::error::{BrainClientError, BrainResult};
use crate::protocol::{BudgetHint, IssueContext, SeatTier, StartRunRequest};
use crate::store::{status, BrainStore, RunRecord, RunUpdate, DEFAULT_BRAIN_URL};

/// Environment variable overriding the Brain origin (operator / dev override).
pub const BRAIN_URL_ENV: &str = "TAMMA_BRAIN_URL";

/// Mode names reported by `brain.status`.
pub const MODE_FREE: &str = "free_basic_local";
pub const MODE_PAID: &str = "paid_tamma_ai";

/// Brain client settings.
#[derive(Debug, Clone)]
pub struct BrainConfig {
    /// `TAMMA_HOME/brain`.
    pub dir: PathBuf,
    /// Overrides the stored Brain URL (from `TAMMA_BRAIN_URL`).
    pub url_override: Option<String>,
    pub http: HttpSettings,
    pub retry: RetryPolicy,
    pub budget: Option<BudgetHint>,
}

impl BrainConfig {
    pub fn new(dir: PathBuf) -> Self {
        BrainConfig {
            dir,
            url_override: None,
            http: HttpSettings::default(),
            retry: RetryPolicy::default(),
            budget: None,
        }
    }

    /// `TAMMA_HOME/brain`, honouring a non-empty `TAMMA_BRAIN_URL`.
    pub fn for_state_root(root: &Path) -> Self {
        let mut cfg = Self::new(root.join("brain"));
        cfg.url_override = std::env::var(BRAIN_URL_ENV)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        cfg
    }
}

// ── IPC params (closed shapes) ──────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigureParams {
    #[serde(default)]
    pub tamma_ai_enabled: Option<bool>,
    #[serde(default)]
    pub brain_url: Option<String>,
}

/// `brain.auth.set_session`. The bearer is wiped from memory on drop and redacted in `Debug`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetSessionParams {
    pub seat_jwt: String,
    #[serde(default)]
    pub seat_tier: Option<SeatTier>,
    #[serde(default)]
    pub auto_register_device: Option<bool>,
}

impl std::fmt::Debug for SetSessionParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetSessionParams")
            .field("seat_tier", &self.seat_tier)
            .field("auto_register_device", &self.auto_register_device)
            .finish_non_exhaustive()
    }
}

impl Drop for SetSessionParams {
    fn drop(&mut self) {
        self.seat_jwt.zeroize();
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterParams {
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeParams {
    #[serde(default)]
    pub device_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueParams {
    pub title: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub language: Option<String>,
}

/// `brain.run.start`: a server-side `workflow_id` plus issue context. Nothing else —
/// user-authored workflow definitions are rejected by `deny_unknown_fields`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunStartParams {
    pub workflow_id: String,
    pub issue: IssueParams,
    #[serde(default)]
    pub client_request_id: Option<String>,
    #[serde(default)]
    pub wait: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunIdParams {
    pub run_id: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunListParams {
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub parent_run_id: Option<String>,
}

// ── service ─────────────────────────────────────────────────────────────────────────────────

type ActiveRuns = Arc<Mutex<HashMap<String, CancellationToken>>>;

pub struct BrainService {
    cfg: BrainConfig,
    store: Arc<BrainStore>,
    device: Arc<DeviceIdentity>,
    session: SessionStore,
    http: reqwest::Client,
    exec: RwLock<Arc<dyn ExactCallExecutor>>,
    active: ActiveRuns,
    shutdown: CancellationToken,
    tasks: tokio_util::task::TaskTracker,
}

impl std::fmt::Debug for BrainService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrainService")
            .field("dir", &self.cfg.dir)
            .field("device", &self.device)
            .finish_non_exhaustive()
    }
}

/// Executor used until a production one is bound: every call is refused (fail closed).
#[derive(Debug)]
pub struct RefusingExecutor;

impl ExactCallExecutor for RefusingExecutor {
    fn execute(
        &self,
        _ctx: &crate::driver::StepContext<'_>,
        call: &crate::protocol::ExactCall,
    ) -> crate::driver::CallOutcome {
        crate::driver::CallOutcome::blocked(format!("{}.no_executor", call.kind()))
    }
}

impl BrainService {
    /// Opens local state (store, device key). Performs no network I/O. Runs that were live
    /// when the process last stopped are marked `interrupted`.
    pub fn open(cfg: BrainConfig, exec: Arc<dyn ExactCallExecutor>) -> BrainResult<Self> {
        let store = Arc::new(BrainStore::open(&cfg.dir)?);
        let interrupted = store.interrupt_live_runs()?;
        if interrupted > 0 {
            tracing::info!(interrupted, "brain runs marked interrupted at startup");
        }
        let device = Arc::new(DeviceIdentity::load_or_create(&cfg.dir)?);
        let session = SessionStore::new(&cfg.dir);
        let http = build_http(&cfg.http)?;
        Ok(BrainService {
            cfg,
            store,
            device,
            session,
            http,
            exec: RwLock::new(exec),
            active: Arc::new(Mutex::new(HashMap::new())),
            shutdown: CancellationToken::new(),
            tasks: tokio_util::task::TaskTracker::new(),
        })
    }

    /// Replaces the step executor (daemon wiring).
    pub fn set_executor(&self, exec: Arc<dyn ExactCallExecutor>) {
        if let Ok(mut g) = self.exec.write() {
            *g = exec;
        }
    }

    fn executor(&self) -> Arc<dyn ExactCallExecutor> {
        self.exec
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| Arc::new(RefusingExecutor))
    }

    pub fn store(&self) -> &Arc<BrainStore> {
        &self.store
    }

    pub fn device(&self) -> &DeviceIdentity {
        &self.device
    }

    /// Effective Brain origin and where it came from (`env` | `config`).
    fn brain_url(&self) -> BrainResult<(String, &'static str)> {
        match &self.cfg.url_override {
            Some(u) => Ok((
                validate_brain_url(u, self.cfg.http.allow_insecure_http)?,
                "env",
            )),
            None => Ok((self.store.settings()?.brain_url, "config")),
        }
    }

    /// Whether a session exists for the effective Brain origin.
    fn signed_in(&self) -> bool {
        self.brain_url()
            .map(|(url, _)| self.session.is_signed_in(&url))
            .unwrap_or(false)
    }

    fn active_count(&self) -> usize {
        self.active.lock().map(|a| a.len()).unwrap_or(0)
    }

    fn cancel_all(&self) {
        if let Ok(a) = self.active.lock() {
            for t in a.values() {
                t.cancel();
            }
        }
    }

    /// Cancels live runs and waits (bounded) for their drivers to record the outcome.
    pub async fn shutdown(&self, timeout: std::time::Duration) {
        self.shutdown.cancel();
        self.cancel_all();
        self.tasks.close();
        let _ = tokio::time::timeout(timeout, self.tasks.wait()).await;
    }

    /// `brain.status` — never includes the bearer or private key material.
    pub fn status(&self) -> BrainResult<Value> {
        let s = self.store.settings()?;
        let (url, source) = match self.brain_url() {
            Ok(v) => v,
            Err(_) => (s.brain_url.clone(), "config"),
        };
        Ok(json!({
            "mode": if s.tamma_ai_enabled { MODE_PAID } else { MODE_FREE },
            "tamma_ai_enabled": s.tamma_ai_enabled,
            "brain_url": url,
            "brain_url_source": source,
            "device_id": self.device.device_id(),
            "key_thumbprint": self.device.thumbprint(),
            "device_registered": s.device_registered,
            "signed_in": self.session.is_signed_in(&url),
            "seat_tier": s.seat_tier,
            "active_runs": self.active_count(),
            "updated_at": s.updated_at,
        }))
    }

    /// `brain.configure`. Turning Tamma AI off cancels live remote runs.
    /// Changing the Brain origin signs out: the stored seat value and device registration
    /// belong to the previous origin and are never offered to a new one.
    pub fn configure(&self, p: ConfigureParams) -> BrainResult<Value> {
        if let Some(url) = &p.brain_url {
            let normalized = validate_brain_url(url, self.cfg.http.allow_insecure_http)?;
            if normalized != self.store.settings()?.brain_url {
                self.cancel_all();
                self.session.clear()?;
                self.store.set_device_registered(false)?;
                self.store.set_seat_tier(SeatTier::Free)?;
                self.store.set_url(&normalized)?;
            }
        }
        if let Some(enabled) = p.tamma_ai_enabled {
            self.store.set_enabled(enabled)?;
            if !enabled {
                self.cancel_all();
            }
        }
        self.status()
    }

    fn require_enabled(&self) -> BrainResult<()> {
        if self.store.settings()?.tamma_ai_enabled {
            Ok(())
        } else {
            Err(BrainClientError::TammaAiDisabled)
        }
    }

    fn client(&self) -> BrainResult<RemoteWorkflowBrain> {
        let (url, _) = self.brain_url()?;
        let bearer = self
            .session
            .load(&url)?
            .ok_or(BrainClientError::NotSignedIn)?;
        Ok(RemoteWorkflowBrain::new(
            self.http.clone(),
            url,
            self.device.clone(),
            Some(bearer),
        ))
    }

    /// `brain.auth.set_session`. Stores the bearer `0600`; returns status only.
    pub async fn set_session(&self, p: SetSessionParams) -> BrainResult<Value> {
        let (origin, _) = self.brain_url()?;
        self.session.save(&origin, &p.seat_jwt)?;
        let tier = p
            .seat_tier
            .or_else(|| unverified_seat_tier(&p.seat_jwt))
            .unwrap_or_default();
        self.store.set_seat_tier(tier)?;
        // A new session may belong to another seat: registration must be re-proven.
        self.store.set_device_registered(false)?;
        let auto = p.auto_register_device.unwrap_or(false);
        drop(p);
        let mut out = self.status()?;
        if auto && self.store.settings()?.tamma_ai_enabled {
            match self.register_device(RegisterParams::default()).await {
                Ok(_) => out = self.status()?,
                Err(e) => {
                    out["auto_register_error"] = json!(e.stable_code());
                }
            }
        }
        Ok(out)
    }

    /// `brain.auth.clear_session`.
    pub fn clear_session(&self) -> BrainResult<Value> {
        self.cancel_all();
        let existed = self.session.clear()?;
        self.store.set_device_registered(false)?;
        self.store.set_seat_tier(SeatTier::Free)?;
        let mut v = self.status()?;
        v["cleared"] = json!(existed);
        Ok(v)
    }

    /// `brain.device.register` (`POST /v1/devices/register`).
    pub async fn register_device(&self, p: RegisterParams) -> BrainResult<Value> {
        self.require_enabled()?;
        let label = match p.label {
            Some(l) => {
                let l = l.trim().to_owned();
                if l.is_empty() || l.chars().count() > 64 || l.chars().any(char::is_control) {
                    return Err(BrainClientError::Invalid(
                        "label must be 1-64 printable characters".into(),
                    ));
                }
                Some(l)
            }
            None => None,
        };
        let resp = self.client()?.register_device(label, None).await?;
        if resp.device_id != self.device.device_id()
            || resp.key_thumbprint != self.device.thumbprint()
        {
            return Err(BrainClientError::Protocol(
                "registration acknowledged a different device key".into(),
            ));
        }
        self.store.set_device_registered(true)?;
        Ok(json!({
            "device_id": resp.device_id,
            "key_thumbprint": resp.key_thumbprint,
            "registered_at_ms": resp.registered_at_ms,
            "device_registered": true,
        }))
    }

    /// `brain.device.revoke` (`POST /v1/devices/revoke`), defaulting to this device.
    pub async fn revoke_device(&self, p: RevokeParams) -> BrainResult<Value> {
        self.require_enabled()?;
        let target = match p.device_id {
            Some(d) => {
                let d = d.trim().to_owned();
                if !is_id(&d) {
                    return Err(BrainClientError::Invalid("invalid device_id".into()));
                }
                d
            }
            None => self.device.device_id().to_owned(),
        };
        let resp = self.client()?.revoke_device(&target).await?;
        let own = target == self.device.device_id();
        if own {
            self.cancel_all();
            self.store.set_device_registered(false)?;
        }
        Ok(json!({"device_id": target, "revoked": resp.revoked, "this_device": own}))
    }

    /// `brain.run.start`. Free mode fails here with `ENTITLEMENT.TAMMA_AI_REQUIRED` before any
    /// request is built (zero network I/O).
    pub async fn run_start(&self, p: RunStartParams) -> BrainResult<Value> {
        self.require_enabled()?;
        if !self.signed_in() {
            return Err(BrainClientError::NotSignedIn);
        }
        if !self.store.settings()?.device_registered {
            return Err(BrainClientError::DeviceNotRegistered);
        }
        let req = StartRunRequest {
            workflow_id: p.workflow_id.trim().to_owned(),
            issue: IssueContext {
                title: p.issue.title.trim().to_owned(),
                summary: p.issue.summary.unwrap_or_default(),
                labels: p.issue.labels.unwrap_or_default(),
                language: p.issue.language.filter(|l| !l.is_empty()),
            },
            client_request_id: p.client_request_id,
        };
        crate::client::validate_start(&req)?;
        let cancel = self.shutdown.child_token();
        let driver = RemoteRunDriver::new(
            self.client()?,
            self.store.clone(),
            self.executor(),
            cancel.clone(),
        )
        .with_budget(self.cfg.budget)
        .with_retry(self.cfg.retry);
        let started = driver.start(&req).await?;
        let run_id = started.run_id.clone();
        let (pack_version, workflow_version) = (
            started.pack_version.clone(),
            started.workflow_version.clone(),
        );
        if let Ok(mut a) = self.active.lock() {
            a.insert(run_id.clone(), cancel);
        }
        let active = self.active.clone();
        let id = run_id.clone();
        let handle = self.tasks.spawn(async move {
            let outcome = driver
                .drive(id.clone(), started.run_token, started.directive, 0)
                .await;
            if let Ok(mut a) = active.lock() {
                a.remove(&id);
            }
            outcome
        });
        if p.wait {
            let outcome = handle.await.unwrap_or(RunOutcome::Failed {
                code: "BRAIN.LOCAL_STATE".into(),
            });
            let mut v = self.run_status(RunIdParams { run_id })?;
            v["outcome"] = json!(outcome.status());
            return Ok(v);
        }
        Ok(json!({
            "run_id": run_id,
            "status": status::RUNNING,
            "workflow_id": req.workflow_id,
            "pack_version": pack_version,
            "workflow_version": workflow_version,
        }))
    }

    fn run_json(&self, r: &RunRecord) -> Value {
        let mut v = serde_json::to_value(r).unwrap_or_else(|_| json!({}));
        let live = self
            .active
            .lock()
            .map(|a| a.contains_key(&r.run_id))
            .unwrap_or(false);
        v["active"] = json!(live);
        v
    }

    /// `brain.run.status`: opaque metadata + child summary (never directive content).
    pub fn run_status(&self, p: RunIdParams) -> BrainResult<Value> {
        let r = self
            .store
            .run(&p.run_id)?
            .ok_or_else(|| BrainClientError::NotFound(format!("brain run `{}`", p.run_id)))?;
        let children = self.store.runs(100, Some(&r.run_id))?;
        let mut v = self.run_json(&r);
        v["children"] = Value::Array(children.iter().map(|c| self.run_json(c)).collect());
        v["children_completed"] = json!(children
            .iter()
            .filter(|c| c.status == status::COMPLETED)
            .count());
        Ok(v)
    }

    /// `brain.run.list`.
    pub fn run_list(&self, p: RunListParams) -> BrainResult<Value> {
        let runs = self
            .store
            .runs(p.limit.unwrap_or(50), p.parent_run_id.as_deref())?;
        Ok(json!({
            "count": runs.len(),
            "runs": runs.iter().map(|r| self.run_json(r)).collect::<Vec<_>>(),
        }))
    }

    /// `brain.run.cancel`.
    pub fn run_cancel(&self, p: RunIdParams) -> BrainResult<Value> {
        let r = self
            .store
            .run(&p.run_id)?
            .ok_or_else(|| BrainClientError::NotFound(format!("brain run `{}`", p.run_id)))?;
        let token = self
            .active
            .lock()
            .ok()
            .and_then(|a| a.get(&p.run_id).cloned());
        let cancelled = match token {
            Some(t) => {
                t.cancel();
                true
            }
            None if !status::is_terminal(&r.status) => {
                self.store.update_run(
                    &r.run_id,
                    &RunUpdate {
                        status: Some(status::CANCELLED),
                        ..Default::default()
                    },
                )?;
                true
            }
            None => false,
        };
        Ok(json!({"run_id": r.run_id, "cancelled": cancelled}))
    }
}

fn is_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Default Brain origin (re-exported for callers rendering settings).
pub fn default_brain_url() -> &'static str {
    DEFAULT_BRAIN_URL
}
