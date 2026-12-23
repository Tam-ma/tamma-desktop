//! `BrainService`: the daemon-facing facade (`brain.*` IPC).
//!
//! Mode invariant: while Tamma AI is **OFF** (the default) no method here contacts
//! `tamma-brain`. Every Brain method checks the local switch first and fails with
//! `ENTITLEMENT.TAMMA_AI_REQUIRED` before building a request. The only exceptions are the
//! explicit, user-initiated browser sign-in / sign-out (`brain.login.*`, `brain.logout`), which
//! talk to the Tamma Desktop identity portal (`auth_url`), never to the Brain. The background
//! seat refresh ([`crate::seat_refresh`]) also talks only to the portal, and only while
//! Tamma AI is ON.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize as _;

use crate::auth_flow::{
    accept_start, rotatable_reason_from_error, validate_auth_url, DeviceAuthClient, DeviceSlot,
    IssuerLogin, IssuerStart, LoginEntry, LoginFlow, LoginSlot, LoginStatus, LoginView, SeatAuth,
    AUTH_URL_ENV, DEFAULT_AUTH_URL,
};
use crate::client::{
    build_http, validate_brain_url, CatalogFetch, HttpSettings, RemoteWorkflowBrain,
};
use crate::device::{
    unverified_seat_tier, unverified_tamma_ai_enabled, DeviceIdentity, SeatSession, SessionStore,
};
use crate::driver::{
    is_wire_id, ExactCallExecutor, HumanAnswer, HumanWaits, RemoteRunDriver, RetryPolicy,
    RunOutcome, DEFAULT_EVENT_POLL,
};
use crate::engine::{token_engine, Engine, Route};
use crate::error::{BrainClientError, BrainResult};
use crate::oidc::{IssuerClient, IssuerVault};
use crate::protocol::{
    limits, ActiveWait, AnsweredBy, AutonomyLevel, AwaitHumanDirective, Decision, ErrorCode,
    EvaluateKind, EvaluateRequest, HaltCode, HaltReason, HumanWaitKind, IssueContext, RunEvent,
    RunEventsRequest, SeatTier, StartRunRequest, WaitingFor, WorkflowCatalogResponse,
};
use crate::scrub::scrub_request_text;
use crate::seat_vault::SeatVault;
use crate::store::{status, BrainStore, RunRecord, RunUpdate, DEFAULT_BRAIN_URL};
use crate::triage::{sanitize_desktop_triage_issue, CellRunPresence, DESKTOP_TRIAGE_WORKFLOW_ID};

/// Environment variable overriding the Brain origin (operator / dev override).
pub const BRAIN_URL_ENV: &str = "TAMMA_BRAIN_URL";

/// Environment variable that marks this app as using a copy of another computer's sign-in
/// (device files plus a seat-only session). Exactly `1` turns it on; anything else is off.
/// Read only from the daemon's process environment, never from config files.
pub const BORROWED_SEAT_ENV: &str = "TAMMA_BORROWED_SEAT";

/// Mode names reported by `brain.status`.
pub const MODE_FREE: &str = "free_basic_local";
pub const MODE_PAID: &str = "paid_tamma_ai";
/// Escalation code of a run the cell refused to go on with whose history it lost (engine 20
/// `history_incomplete`): nothing tells how it ended, so it is neither redone nor skipped.
/// Only the code is kept: the app and the CLI word it in the person's language.
pub const HISTORY_INCOMPLETE: &str = "history_incomplete";
/// Escalation code of a run whose resume the cell refused with an answer asking again would
/// only repeat (a `400`, a `403`, a `422`, a run token it does not know, an answer that
/// cannot be read): the person is asked, never left to try for ever.
pub const RESUME_REFUSED: &str = "resume_refused";
/// Escalation code of a run the cell says it finished while Tamma was stopped, without saying
/// how in a way this computer can end it with (an older cell's `409 instance_finished`, or
/// an ending such as `completed` read from its events without the run's receipt): it is
/// neither started afresh nor ended on a guess, and the person is asked.
pub const ENDED_ON_CELL: &str = "ended_on_cell";
/// Escalation code of a run the cell moved to a new run token at its resume when this computer
/// could not keep that token: the old one is spent on the cell, so going on (or asking again
/// later) with it cannot work, and the person is asked.
pub const RUN_TOKEN_NOT_KEPT: &str = "run_token_not_kept";

/// Brain client settings.
#[derive(Debug, Clone)]
pub struct BrainConfig {
    /// `TAMMA_HOME/brain`.
    pub dir: PathBuf,
    /// Overrides the stored Brain URL (from `TAMMA_BRAIN_URL`).
    pub url_override: Option<String>,
    /// Overrides the identity portal origin (from `TAMMA_AUTH_URL`; default
    /// `https://desktop.tamma.dev`).
    pub auth_url_override: Option<String>,
    /// Length of one poll-interval "second" in the device flow (tests shrink it).
    pub login_poll_unit: std::time::Duration,
    pub http: HttpSettings,
    pub retry: RetryPolicy,
    /// How often a run paused on a question reads its events (tests shrink it).
    pub event_poll: std::time::Duration,
    /// The sign-in and device belong to another computer (`TAMMA_BORROWED_SEAT=1`): sign-in,
    /// sign-out, unlinking and GitHub disconnect are refused, and the seat is never refreshed
    /// in the background.
    pub borrowed_seat: bool,
    /// Retry delays of the background seat refresh after a transient failure (tests shrink
    /// them).
    pub refresh_backoff: Vec<std::time::Duration>,
    /// Where the seat sign-in and the device private key are kept: the OS keychain in tammad
    /// ([`crate::seat_vault`]). Never a file.
    pub vault: Arc<dyn SeatVault>,
}

impl BrainConfig {
    /// A config for the data folder `dir`. Its vault is an in-memory one in a test binary and
    /// otherwise [`crate::seat_vault::NoSeatVault`] (every sign-in fails closed) until the owner
    /// sets the OS keychain.
    pub fn new(dir: PathBuf) -> Self {
        BrainConfig {
            vault: crate::seat_vault::default_for(&dir),
            dir,
            url_override: None,
            auth_url_override: None,
            login_poll_unit: std::time::Duration::from_secs(1),
            http: HttpSettings::default(),
            retry: RetryPolicy::default(),
            event_poll: DEFAULT_EVENT_POLL,
            borrowed_seat: false,
            refresh_backoff: crate::seat_refresh::DEFAULT_REFRESH_BACKOFF.to_vec(),
        }
    }

    /// `TAMMA_HOME/brain`, honouring a non-empty `TAMMA_BRAIN_URL` / `TAMMA_AUTH_URL` and
    /// `TAMMA_BORROWED_SEAT=1`.
    pub fn for_state_root(root: &Path) -> Self {
        let env = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let mut cfg = Self::new(root.join("brain"));
        cfg.url_override = env(BRAIN_URL_ENV);
        cfg.auth_url_override = env(AUTH_URL_ENV);
        cfg.borrowed_seat = borrowed_seat_value(std::env::var(BORROWED_SEAT_ENV).ok().as_deref());
        cfg
    }
}

/// Whether a `TAMMA_BORROWED_SEAT` value turns borrowed-seat mode on: exactly `1`.
pub fn borrowed_seat_value(v: Option<&str>) -> bool {
    v == Some("1")
}

// ── IPC params (closed shapes) ──────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigureParams {
    #[serde(default)]
    pub tamma_ai_enabled: Option<bool>,
    #[serde(default)]
    pub brain_url: Option<String>,
    /// A paid seat's engine (`full` or `lite`). A free seat always uses Lite.
    #[serde(default)]
    pub engine: Option<Engine>,
}

/// The engine one Tamma AI run started on: ids and the engine only (no paths, emails or
/// tokens).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineUse {
    /// The server's run id.
    pub run_id: String,
    pub workflow_id: String,
    /// The engine that sealed the run's token (the route's when the token is opaque).
    pub engine: Engine,
    /// The engine the route asked for (the seat's tier and choice).
    pub requested: Engine,
}

/// Told once a run has started on an engine (the daemon records `TAMMA_AI.RUN.ENGINE`).
pub type EngineObserver = Arc<dyn Fn(&EngineUse) + Send + Sync>;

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

/// `brain.auth.enroll_test_seat`: an owner-made test seat's one-time enrollment code (from a
/// file or stdin, never argv or the environment). Wiped on drop, redacted in `Debug`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollTestSeatParams {
    pub enrollment_code: String,
    #[serde(default)]
    pub label: Option<String>,
}

impl std::fmt::Debug for EnrollTestSeatParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrollTestSeatParams")
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

impl Drop for EnrollTestSeatParams {
    fn drop(&mut self) {
        self.enrollment_code.zeroize();
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterParams {
    #[serde(default)]
    pub label: Option<String>,
}

/// `brain.login.start`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginStartParams {
    #[serde(default)]
    pub label: Option<String>,
}

/// `brain.login.status` / `brain.login.cancel`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginIdParams {
    #[serde(default)]
    pub login_id: Option<String>,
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
    /// Engine 8: closed scalar inputs required by the flow (`{name: value}`, never free text).
    #[serde(default)]
    pub inputs: std::collections::BTreeMap<String, crate::protocol::ReportValue>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunIdParams {
    pub run_id: String,
}

/// `brain.run.respond`: answers the question or approval a paused run waits on. Ids only, plus
/// the optional answer text, which goes to `POST /v1/workflows/respond` and nowhere else
/// (wiped on drop, never printed by `Debug`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRespondParams {
    pub run_id: String,
    pub wait_id: String,
    pub choice: String,
    #[serde(default)]
    pub answer: Option<String>,
    /// Who gave the answer: `user` (a person) or `auto` (an automation). Required; never
    /// defaults to `user`.
    pub answered_by: AnsweredBy,
}

impl std::fmt::Debug for RunRespondParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunRespondParams")
            .field("run_id", &self.run_id)
            .field("wait_id", &self.wait_id)
            .field("choice", &self.choice)
            .field("has_answer", &self.answer.is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for RunRespondParams {
    fn drop(&mut self) {
        if let Some(a) = self.answer.as_mut() {
            a.zeroize();
        }
    }
}

/// `brain.run.pending`: one run (and its child runs), or every paused run when omitted.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunPendingParams {
    #[serde(default)]
    pub run_id: Option<String>,
}

/// `brain.run.events`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunEventsParams {
    pub run_id: String,
    #[serde(default)]
    pub after_seq: Option<u32>,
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

/// What [`BrainService::login_flow`] needs besides the service itself.
struct LoginParts<'a> {
    auth: DeviceAuthClient,
    brain_origin: String,
    brain_source: &'static str,
    label: Option<String>,
    view: &'a LoginView,
    initial_retried: bool,
    issuer: Option<IssuerLogin>,
}

type LocalRunObserver = Arc<dyn Fn(&str, &str) + Send + Sync>;
pub type RunStartedObserver = Arc<dyn Fn(&str, Option<bool>) -> BrainResult<()> + Send + Sync>;

pub struct BrainService {
    standalone_finished: Option<LocalRunObserver>,
    engine_observer: Option<EngineObserver>,
    cfg: BrainConfig,
    store: Arc<BrainStore>,
    device: DeviceSlot,
    session: SessionStore,
    http: reqwest::Client,
    exec: RwLock<Arc<dyn ExactCallExecutor>>,
    /// Holds the OpenID Connect sign-in service's refresh token (the OS keychain in tammad).
    issuer_vault: RwLock<Arc<dyn IssuerVault>>,
    active: ActiveRuns,
    waits: HumanWaits,
    shutdown: CancellationToken,
    tasks: tokio_util::task::TaskTracker,
    /// Serializes seat refreshes (a refresh value is single-use) and session writes.
    refresh_lock: Arc<tokio::sync::Mutex<()>>,
    login: LoginSlot,
    /// Wakes the background seat refresher when the session or settings change.
    seat_changed: Arc<tokio::sync::Notify>,
    /// Whether the background refresher was started (it runs once).
    refresher_started: std::sync::atomic::AtomicBool,
    /// Stops the background refresher (at shutdown, or when the service is dropped).
    refresher_cancel: CancellationToken,
    /// Monotonic epoch bumped on every origin change, sign-out, or seat switch so an in-flight
    /// catalog fetch for a previous seat can never commit into the cache afterward.
    catalog_epoch: std::sync::atomic::AtomicU64,
}

impl Drop for BrainService {
    fn drop(&mut self) {
        self.refresher_cancel.cancel();
    }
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
        // The device key is read from the keychain on first use, not here: Free mode never
        // reads it.
        let device =
            DeviceSlot::new(cfg.dir.clone(), cfg.vault.clone()).borrowed(cfg.borrowed_seat);
        let session = SessionStore::new(&cfg.dir, cfg.vault.clone());
        // Also woken when any refresh ends.
        let seat_changed = session.changed();
        let http = build_http(&cfg.http)?;
        let shutdown = CancellationToken::new();
        let refresher_cancel = shutdown.child_token();
        Ok(BrainService {
            standalone_finished: None,
            engine_observer: None,
            cfg,
            store,
            device,
            session,
            http,
            exec: RwLock::new(exec),
            issuer_vault: RwLock::new(Arc::new(crate::oidc::NoVault)),
            active: Arc::new(Mutex::new(HashMap::new())),
            waits: HumanWaits::default(),
            shutdown,
            tasks: tokio_util::task::TaskTracker::new(),
            refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
            login: Arc::new(Mutex::new(None)),
            seat_changed,
            refresher_started: std::sync::atomic::AtomicBool::new(false),
            refresher_cancel,
            catalog_epoch: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Starts the background seat refresh ([`crate::seat_refresh`]): the stored seat is renewed
    /// about a minute before it expires. Never with `TAMMA_BORROWED_SEAT=1`. Stops at
    /// [`Self::shutdown`] or when the service is dropped. Needs a Tokio runtime. Starting it
    /// again does nothing.
    pub fn start_seat_refresher(self: &Arc<Self>) {
        if self.cfg.borrowed_seat
            || self
                .refresher_started
                .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        self.tasks.spawn(crate::seat_refresh::run(
            Arc::downgrade(self),
            self.seat_changed.clone(),
            self.refresher_cancel.clone(),
            self.cfg.refresh_backoff.clone(),
        ));
    }

    /// Tells the background refresher to look at the stored session again.
    fn seat_changed(&self) {
        self.seat_changed.notify_one();
    }

    /// When the stored session is next due for a background refresh.
    pub(crate) fn refresh_plan(&self) -> crate::seat_refresh::Plan {
        use crate::seat_refresh::Plan;
        if self.cfg.borrowed_seat
            || !self.planning_enabled().unwrap_or(false)
            || !self.store.workflow_consent().unwrap_or(false)
        {
            return Plan::Idle;
        }
        if self.session.refreshing() {
            // A request's refresh is out (its value is off disk until it ends).
            return Plan::Busy;
        }
        let Ok(Some(s)) = self.current_session() else {
            return Plan::Idle;
        };
        let auth = self.auth_url().ok().map(|(a, _)| a);
        let bound = s.auth_origin.is_some() && s.auth_origin == auth;
        match (s.refresh_token.is_some() && bound, s.expires_at_ms) {
            (true, Some(e)) => Plan::for_expiry(e),
            _ => Plan::Idle,
        }
    }

    /// One background refresh, through the same path and lock as a request's lazy one.
    pub(crate) async fn refresh_ahead(&self) -> BrainResult<crate::auth_flow::RefreshAhead> {
        if self.cfg.borrowed_seat {
            return Ok(crate::auth_flow::RefreshAhead::NotRefreshable);
        }
        self.seat_auth()?.refresh_ahead().await
    }

    /// Registers the callback told, once per started run, which engine it runs on.
    pub fn with_engine_observer(mut self, observer: EngineObserver) -> Self {
        self.engine_observer = Some(observer);
        self
    }

    /// Tells the engine observer which engine a run started on.
    pub(crate) fn report_engine(
        &self,
        workflow_id: &str,
        route: Route,
        run_id: &str,
        run_token: &str,
    ) {
        let Some(observer) = &self.engine_observer else {
            return;
        };
        observer(&EngineUse {
            run_id: run_id.to_owned(),
            workflow_id: workflow_id.to_owned(),
            engine: token_engine(run_token).unwrap_or(route.engine()),
            requested: route.engine(),
        });
    }

    /// Registers a callback invoked when a standalone `brain.run.start` finishes so the daemon
    /// can record a local completion check for it.
    pub fn with_standalone_observer(mut self, observer: LocalRunObserver) -> Self {
        self.standalone_finished = Some(observer);
        self
    }

    /// Replaces the step executor (daemon wiring).
    pub fn set_executor(&self, exec: Arc<dyn ExactCallExecutor>) {
        if let Ok(mut g) = self.exec.write() {
            *g = exec;
        }
    }

    /// Sets where the sign-in service's refresh token is kept (daemon wiring: the OS
    /// keychain). Without one, nothing is kept and every sign-in is a full sign-in.
    pub fn set_issuer_vault(&self, vault: Arc<dyn IssuerVault>) {
        if let Ok(mut g) = self.issuer_vault.write() {
            *g = vault;
        }
    }

    fn issuer_vault(&self) -> Arc<dyn IssuerVault> {
        self.issuer_vault
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| Arc::new(crate::oidc::NoVault))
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

    /// This installation's device identity, read from the keychain (or made) on first use.
    pub fn device(&self) -> BrainResult<Arc<DeviceIdentity>> {
        self.device.current()
    }

    /// This installation's device id without reading the keychain (`None` before the first
    /// identity is made).
    pub fn device_id(&self) -> Option<String> {
        self.device.public().map(|(id, _)| id)
    }

    /// Whether this app uses another computer's sign-in (`TAMMA_BORROWED_SEAT=1`).
    pub fn borrowed_seat(&self) -> bool {
        self.cfg.borrowed_seat
    }

    /// Refuses (fail closed) an action that would change the borrowed sign-in or device.
    pub(crate) fn refuse_if_borrowed(&self) -> BrainResult<()> {
        if self.cfg.borrowed_seat {
            return Err(BrainClientError::BorrowedSeat);
        }
        Ok(())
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

    /// Effective identity portal origin and where it came from (`env` | `default`).
    fn auth_url(&self) -> BrainResult<(String, &'static str)> {
        match &self.cfg.auth_url_override {
            Some(u) => Ok((
                validate_auth_url(u, self.cfg.http.allow_insecure_http)?,
                "env",
            )),
            None => Ok((DEFAULT_AUTH_URL.to_owned(), "default")),
        }
    }

    /// The session bound to the effective Brain origin (and identity portal, if it has one).
    fn current_session(&self) -> BrainResult<Option<SeatSession>> {
        let (url, _) = self.brain_url()?;
        let auth = self.auth_url().ok().map(|(a, _)| a);
        self.session.load_session(&url, auth.as_deref())
    }

    /// Whether a session exists for the effective Brain origin.
    fn signed_in(&self) -> bool {
        matches!(self.current_session(), Ok(Some(_)))
    }

    /// Whether `ss` is entitled to Tamma AI: portal metadata when present, else the unverified
    /// `tamma_ai_enabled` JWT claim, else `seat_tier != SeatTier::Free` if the claim is absent.
    fn session_entitled(s: &crate::store::BrainSettings, ss: &SeatSession) -> bool {
        ss.tamma_ai_enabled
            .or_else(|| unverified_tamma_ai_enabled(&ss.seat_jwt))
            .unwrap_or(s.seat_tier != SeatTier::Free)
    }

    /// Whether the current session for the effective Brain origin is entitled to Tamma AI.
    fn entitled(&self) -> bool {
        let Ok(s) = self.store.settings() else {
            return false;
        };
        let Ok(Some(ss)) = self.current_session() else {
            return false;
        };
        Self::session_entitled(&s, &ss)
    }

    fn needs_registration(s: &crate::store::BrainSettings) -> bool {
        !s.registered_for(s.route())
            || (s.route().is_chosen_lite() && !s.registered_on(Engine::Full))
    }

    /// The key the current seat's GitHub App state is stored under (see
    /// [`crate::github_app::seat_key`]), or `None` when signed out or the seat does not name
    /// a tenant and seat id.
    pub fn github_seat_key(&self) -> Option<String> {
        let session = self.current_session().ok().flatten()?;
        crate::github_app::seat_key(&session.brain_origin, &session.seat_jwt)
    }

    /// Whether a Tamma account is signed in for the effective Brain origin (never reads or
    /// returns the seat value).
    pub fn is_signed_in(&self) -> bool {
        self.signed_in()
    }

    /// The current seat value for another Tamma service bound to the same seat (hosted Lawh),
    /// renewed silently when it is close to expiry. `NotSignedIn` when signed out. Callers
    /// send it only with a DPoP proof from [`Self::device`] and never log it.
    pub async fn seat_bearer(&self) -> BrainResult<zeroize::Zeroizing<String>> {
        if self.current_session()?.is_none() {
            return Err(BrainClientError::NotSignedIn);
        }
        self.seat_auth()?.bearer().await
    }

    /// Stable account identity (`sub` or `user_id`) for the currently signed-in session, if any.
    /// Email-only sessions without a stable subject return `None` so peer verification fails closed.
    /// Never returns tokens.
    pub fn signed_in_identity(&self) -> Option<String> {
        let session = self.current_session().ok().flatten()?;
        crate::device::unverified_seat_subject(&session.seat_jwt)
    }

    fn login_view(&self) -> Option<LoginView> {
        self.login
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|e| e.view.clone()))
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

    /// `brain.workflow_consent` (local state only; no network I/O).
    pub fn accept_workflow_consent(&self) -> BrainResult<Value> {
        self.store.accept_workflow_consent()?;
        self.seat_changed();
        Ok(json!({"accepted": true}))
    }

    pub fn planning_enabled(&self) -> BrainResult<bool> {
        Ok(self.store.settings()?.tamma_ai_enabled)
    }

    /// The engine new runs use while Tamma AI is on, `None` while it is off (only this
    /// computer's own flows run then). Local state only: no network I/O, no keychain read.
    pub fn active_engine(&self) -> BrainResult<Option<Engine>> {
        let s = self.store.settings()?;
        Ok(s.tamma_ai_enabled.then(|| s.route().engine()))
    }

    /// `brain.status` — never includes the seat value, refresh value, device code or private
    /// key material.
    pub fn status(&self) -> BrainResult<Value> {
        let s = self.store.settings()?;
        let (url, source) = match self.brain_url() {
            Ok(v) => v,
            Err(_) => (s.brain_url.clone(), "config"),
        };
        let (auth_url, auth_source) = match self.auth_url() {
            Ok(v) => v,
            Err(_) => (String::new(), "invalid"),
        };
        let session = self.current_session();
        // A locked keychain reads as signed out, and says so.
        let mut keychain_unavailable =
            matches!(session, Err(BrainClientError::KeychainUnavailable));
        let session = session.ok().flatten();
        let entitled = session
            .as_ref()
            .is_some_and(|ss| Self::session_entitled(&s, ss));
        let expires = session.as_ref().and_then(|ss| ss.expires_at_ms);
        // While a refresh is out its value is not on disk; the seat is still refreshable.
        let refreshable = !self.cfg.borrowed_seat
            && session
                .as_ref()
                .is_some_and(|ss| ss.refresh_token.is_some() || self.session.refreshing());
        let email = session.as_ref().and_then(|ss| ss.email.clone());
        let signed_in = session.is_some();
        drop(session);
        // With Tamma AI on, the identity is loaded (made on first use); Free mode reads only
        // the public `device.json`, never the device key. A locked keychain shows the public
        // record too.
        let loaded = s.tamma_ai_enabled.then(|| self.device.current());
        keychain_unavailable |= matches!(loaded, Some(Err(BrainClientError::KeychainUnavailable)));
        let device = loaded
            .and_then(Result::ok)
            .map(|d| (d.device_id().to_owned(), d.thumbprint()))
            .or_else(|| self.device.public());
        let route = s.route();
        Ok(json!({
            "mode": if s.tamma_ai_enabled { MODE_PAID } else { MODE_FREE },
            "tamma_ai_enabled": s.tamma_ai_enabled,
            "workflow_consent": self.store.workflow_consent()?,
            "brain_url": url,
            "brain_url_source": source,
            "device_id": device.as_ref().map(|(id, _)| id),
            "key_thumbprint": device.as_ref().map(|(_, thumbprint)| thumbprint),
            "device_registered": s.registered_for(route),
            // Registered with the full Brain: GitHub updates and `desktop-requirements` need
            // it whatever engine new runs use.
            "full_registered": s.registered_on(Engine::Full),
            "signed_in": signed_in,
            "email": email,
            "seat_tier": s.seat_tier,
            // The engine new runs use, the paid-seat choice, and whether the choice applies
            // (a free seat always uses Lite).
            "engine": route.engine(),
            "engine_choice": s.engine,
            "engine_choosable": s.seat_tier != SeatTier::Free,
            "tamma_ai_entitled": entitled,
            "seat_expires_at_ms": expires,
            "seat_refreshable": refreshable,
            "auth_url": auth_url,
            "auth_url_source": auth_source,
            "active_login": self.login_view(),
            "active_runs": self.active_count(),
            // Sign-in, sign-out, unlinking and GitHub disconnect are refused.
            "borrowed_seat": self.cfg.borrowed_seat,
            // The sign-in could not be read: the OS keychain is locked or unavailable.
            "keychain_unavailable": keychain_unavailable,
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
                self.catalog_epoch
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.store.clear_catalog()?;
                // GitHub updates (cursor, installation, bindings) belong to the old seat.
                self.store.gh_reset()?;
            }
        }
        if let Some(engine) = p.engine {
            // Live runs stay on the engine that sealed their tokens; new ones use this.
            self.store.set_engine(engine)?;
        }
        if let Some(enabled) = p.tamma_ai_enabled {
            let was = self.store.settings()?.tamma_ai_enabled;
            self.store.set_enabled(enabled)?;
            if !enabled {
                self.cancel_all();
                // Tamma AI off: GitHub updates stop at once (no request stays held).
                if was {
                    self.store.gh_reset()?;
                }
            }
        }
        // Tamma AI on/off and the Brain origin decide whether the seat is refreshed.
        self.seat_changed();
        self.status()
    }

    /// `brain.configure`, then, when the engine was set or Tamma AI was requested on and this
    /// device is not registered for the route it now takes, registers it there (best effort, as
    /// sign-in does: a failure is reported as `auto_register_error`). Only with Tamma AI on,
    /// signed in, entitled and the notice accepted, so nothing is sent otherwise.
    pub async fn configure_and_register(&self, p: ConfigureParams) -> BrainResult<Value> {
        let engine_set = p.engine.is_some();
        let enable_requested = p.tamma_ai_enabled == Some(true);
        let mut out = self.configure(p)?;
        let s = self.store.settings()?;
        if (engine_set || enable_requested)
            && s.tamma_ai_enabled
            && self.signed_in()
            && self.entitled()
            && self.store.workflow_consent()?
            && Self::needs_registration(&s)
        {
            match self.register_device(RegisterParams::default()).await {
                Ok(_) => out = self.status()?,
                Err(e) => out["auto_register_error"] = json!(e.stable_code()),
            }
        }
        Ok(out)
    }

    fn require_enabled(&self) -> BrainResult<()> {
        if self.store.settings()?.tamma_ai_enabled {
            Ok(())
        } else {
            Err(BrainClientError::TammaAiDisabled)
        }
    }

    /// A Brain client whose bearer is the stored session, refreshed silently near expiry and
    /// once after a `401`.
    pub(crate) fn client(&self) -> BrainResult<RemoteWorkflowBrain> {
        let (url, _) = self.brain_url()?;
        if self.current_session()?.is_none() {
            return Err(BrainClientError::NotSignedIn);
        }
        let seat = Arc::new(self.seat_auth()?);
        Ok(RemoteWorkflowBrain::with_seat_auth(
            self.http.clone(),
            url,
            self.device.current()?,
            seat,
            self.store.clone(),
        ))
    }

    /// The stored session as a managed bearer for the effective Brain origin: the one refresh
    /// path, shared by requests and the background refresher.
    ///
    /// A borrowed seat gets no portal client: its refresh value (if the files hold one) is
    /// never sent, by a request or otherwise.
    fn seat_auth(&self) -> BrainResult<SeatAuth> {
        let (url, _) = self.brain_url()?;
        let auth = self
            .auth_url()
            .ok()
            .filter(|_| !self.cfg.borrowed_seat)
            .map(|(a, _)| DeviceAuthClient::new(self.http.clone(), a));
        Ok(SeatAuth::new(
            self.session.clone(),
            url,
            auth,
            self.device.clone(),
            self.store.clone(),
            self.refresh_lock.clone(),
            self.tasks.clone(),
        ))
    }

    // ── browser sign-in (RFC 8628 device flow against the identity portal) ─────────────────

    /// `brain.login.start`: asks the identity portal for a device code bound to this device's
    /// id and key thumbprint and polls for approval in the background. Returns only the user
    /// code and verification link (never the device code). A pending sign-in is returned
    /// as is (one flow at a time).
    pub async fn login_start(&self, p: LoginStartParams) -> BrainResult<Value> {
        // A sign-in would replace the other computer's sign-in (same device id).
        self.refuse_if_borrowed()?;
        let label = valid_label(p.label)?;
        if let Some(v) = self
            .login_view()
            .filter(|v| v.status == LoginStatus::Pending)
        {
            return to_json(&v);
        }
        let (auth_url, _) = self.auth_url()?;
        let (brain_origin, brain_source) = self.brain_url()?;
        let auth = DeviceAuthClient::new(self.http.clone(), auth_url);
        // An OpenID Connect sign-in service named by the portal comes first.
        if let Some(client) = self.issuer_client(&auth).await {
            return self
                .issuer_login_start(auth, client, brain_origin, brain_source, label)
                .await;
        }
        let device = self.device.current()?;
        let (started, restarted_reason) = match auth.start(&device, label.as_deref()).await {
            Ok(s) => (s, None),
            Err(e) => {
                if let Some(reason) = rotatable_reason_from_error(&e) {
                    let next_device = self.device.rotate()?;
                    let _ = self.store.set_device_registered(false);
                    tracing::info!(
                        reason,
                        old_device_id = %device.device_id(),
                        new_device_id = %next_device.device_id(),
                        "device identity rotated after start rejection; retrying sign-in once"
                    );
                    let s = auth.start(&next_device, label.as_deref()).await?;
                    (s, Some(reason.to_owned()))
                } else {
                    return Err(e);
                }
            }
        };
        let login_id = format!("login-{}", uuid::Uuid::new_v4().simple());
        let (device_code, mut view, interval, deadline) = accept_start(
            started,
            self.cfg.http.allow_insecure_http,
            login_id,
            auth.base_url(),
        )?;
        let initial_retried = restarted_reason.is_some();
        view.reason = restarted_reason;
        let flow = self.login_flow(LoginParts {
            auth,
            brain_origin,
            brain_source,
            label,
            view: &view,
            initial_retried,
            issuer: None,
        });
        self.tasks.spawn(flow.run(device_code, interval, deadline));
        to_json(&view)
    }

    /// The OpenID Connect sign-in service the portal names, if any. Any failure to learn it
    /// (an older portal, a bad answer) means today's portal sign-in.
    async fn issuer_client(&self, auth: &DeviceAuthClient) -> Option<IssuerClient> {
        let cfg = match auth.sign_in_config().await {
            Ok(c) => c.oidc?,
            Err(e) => {
                tracing::debug!(code = %e.stable_code(), "sign-in config unavailable; using the portal sign-in");
                return None;
            }
        };
        match IssuerClient::new(self.http.clone(), &cfg, self.cfg.http.allow_insecure_http) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(code = %e.stable_code(), "ignoring an invalid sign-in service config");
                None
            }
        }
    }

    /// `brain.login.start` at the sign-in service: silently with the refresh token in the
    /// vault when there is one, otherwise with a device code shown to the person.
    async fn issuer_login_start(
        &self,
        auth: DeviceAuthClient,
        client: IssuerClient,
        brain_origin: String,
        brain_source: &'static str,
        label: Option<String>,
    ) -> BrainResult<Value> {
        // The sign-in ends bound to the device key: a locked keychain fails here, before a
        // browser sign-in is opened.
        self.device.current()?;
        let vault = self.issuer_vault();
        let login_id = format!("login-{}", uuid::Uuid::new_v4().simple());
        let (start, view) = if client.stored_refresh(vault.as_ref()).is_some() {
            // Pending with no code: the UI waits while the flow signs in, and shows the code
            // if the service asks the person to sign in again.
            let view = LoginView {
                login_id,
                status: LoginStatus::Pending,
                user_code: None,
                verification_uri: None,
                verification_uri_complete: None,
                expires_at_ms: None,
                detail: None,
                reason: None,
                email: None,
                seat_tier: None,
                tamma_ai_enabled: None,
                device_registered: None,
            };
            (IssuerStart::Silent, view)
        } else {
            let endpoints = client.discover().await?;
            let started = client.device_authorize(&endpoints).await?;
            let (device_code, view, interval, deadline_ms) = accept_start(
                started,
                self.cfg.http.allow_insecure_http,
                login_id,
                client.issuer(),
            )?;
            (
                IssuerStart::Device {
                    endpoints,
                    device_code,
                    interval,
                    deadline_ms,
                },
                view,
            )
        };
        let flow = self.login_flow(LoginParts {
            auth,
            brain_origin,
            brain_source,
            label,
            view: &view,
            initial_retried: false,
            issuer: Some(IssuerLogin { client, vault }),
        });
        self.tasks.spawn(flow.run_issuer(start));
        to_json(&view)
    }

    /// Makes `view` the current sign-in (cancelling an older one) and builds its flow.
    fn login_flow(&self, p: LoginParts<'_>) -> LoginFlow {
        let cancel = self.shutdown.child_token();
        if let Ok(mut slot) = self.login.lock() {
            if let Some(old) = slot.take() {
                old.cancel.cancel();
            }
            *slot = Some(LoginEntry {
                view: p.view.clone(),
                cancel: cancel.clone(),
            });
        }
        let active = self.active.clone();
        LoginFlow {
            auth: p.auth,
            http: self.http.clone(),
            device: self.device.clone(),
            store: self.store.clone(),
            session: self.session.clone(),
            refresh_lock: self.refresh_lock.clone(),
            brain_origin: p.brain_origin,
            adopt_brain_url: p.brain_source == "config",
            allow_insecure_http: self.cfg.http.allow_insecure_http,
            label: p.label,
            poll_unit: self.cfg.login_poll_unit,
            slot: self.login.clone(),
            login_id: p.view.login_id.clone(),
            cancel,
            initial_retried: p.initial_retried,
            seat_changed: self.seat_changed.clone(),
            cancel_runs: Arc::new(move || {
                if let Ok(a) = active.lock() {
                    for t in a.values() {
                        t.cancel();
                    }
                }
            }),
            issuer: p.issuer,
        }
    }

    fn login_entry_view(&self, login_id: Option<&str>) -> BrainResult<LoginView> {
        let v = self
            .login_view()
            .ok_or_else(|| BrainClientError::NotFound("no sign-in has been started".into()))?;
        match login_id {
            Some(id) if id != v.login_id => {
                Err(BrainClientError::NotFound(format!("sign-in `{id}`")))
            }
            _ => Ok(v),
        }
    }

    /// `brain.login.status`.
    pub fn login_status(&self, p: LoginIdParams) -> BrainResult<Value> {
        to_json(&self.login_entry_view(p.login_id.as_deref())?)
    }

    /// `brain.login.cancel`: stops the background poller of a pending sign-in.
    pub fn login_cancel(&self, p: LoginIdParams) -> BrainResult<Value> {
        self.login_entry_view(p.login_id.as_deref())?;
        let mut cancelled = false;
        if let Ok(mut slot) = self.login.lock() {
            if let Some(e) = slot.as_mut() {
                if e.view.status == LoginStatus::Pending {
                    e.cancel.cancel();
                    e.view.status = LoginStatus::Cancelled;
                    e.view.user_code = None;
                    e.view.verification_uri = None;
                    e.view.verification_uri_complete = None;
                    cancelled = true;
                }
            }
        }
        let mut v = to_json(&self.login_entry_view(None)?)?;
        v["cancelled"] = json!(cancelled);
        Ok(v)
    }

    /// `brain.logout`: cancels a pending sign-in and live runs, revokes the refresh value at
    /// the identity portal it is bound to (best effort), and removes the session.
    pub async fn logout(&self) -> BrainResult<Value> {
        // The session and device files belong to whoever lent them: nothing is cleared,
        // revoked or rotated.
        self.refuse_if_borrowed()?;
        if let Ok(slot) = self.login.lock() {
            if let Some(e) = slot.as_ref() {
                e.cancel.cancel();
            }
        }
        self.cancel_all();
        let guard = self.refresh_lock.lock().await;
        let device = self.device.current()?;
        let mut revoked = false;
        if let Some(s) = self.session.load_any()? {
            if let (Some(current), Some(bound), Ok((auth_url, _))) =
                (&s.refresh_token, &s.auth_origin, self.auth_url())
            {
                if *bound == auth_url {
                    let auth = DeviceAuthClient::new(self.http.clone(), auth_url);
                    match tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        auth.revoke(current, &device),
                    )
                    .await
                    {
                        Ok(Ok(r)) => revoked = r,
                        Ok(Err(e)) => tracing::debug!(
                            code = %e.stable_code(),
                            "sign-out could not revoke at the portal; clearing locally"
                        ),
                        Err(_) => tracing::debug!("sign-out revoke timed out; clearing locally"),
                    }
                }
            }
        }
        let existed = self.session.clear()?;
        // The sign-in service's refresh token goes too: the next sign-in is a full one.
        if let Err(e) = self.issuer_vault().delete(crate::oidc::VAULT_KEY) {
            tracing::warn!(code = %e.stable_code(), "sign-out could not clear the sign-in service vault");
        }
        if existed || revoked {
            let next_device = self.device.rotate()?;
            tracing::info!(
                old_device_id = %device.device_id(),
                new_device_id = %next_device.device_id(),
                "rotated device identity after sign-out"
            );
        }
        drop(guard);
        self.store.set_device_registered(false)?;
        self.store.set_seat_tier(SeatTier::Free)?;
        self.catalog_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.store.clear_catalog()?;
        // GitHub updates belong to the seat that connected them (its cursor would acknowledge
        // another seat's events).
        self.store.gh_reset()?;
        self.seat_changed();
        let mut v = self.status()?;
        v["signed_out"] = json!(existed);
        v["revoked"] = json!(revoked);
        Ok(v)
    }

    /// `brain.auth.set_session`. Stores the bearer in the OS keychain; returns status only.
    pub async fn set_session(&self, p: SetSessionParams) -> BrainResult<Value> {
        let (origin, _) = self.brain_url()?;
        let previous = self.session.load_any()?;
        // Another seat: its GitHub state is forgotten before the new session is saved.
        if crate::github_app::seat_changed(previous.as_ref(), &origin, &p.seat_jwt) {
            self.store.gh_reset()?;
            self.catalog_epoch
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.store.clear_catalog()?;
        }
        drop(previous);
        self.session.save(&origin, &p.seat_jwt)?;
        self.seat_changed();
        // The tier the edge router reads from the seat value wins over the caller's hint: it
        // picks the engine.
        let tier = unverified_seat_tier(&p.seat_jwt)
            .or(p.seat_tier)
            .unwrap_or_default();
        self.store.set_seat_tier(tier)?;
        // A new session may belong to another seat: registration must be re-proven, and
        // GitHub updates connected by another seat are forgotten.
        self.store.set_device_registered(false)?;
        let auto = p.auto_register_device.unwrap_or(false);
        drop(p);
        let mut out = self.status()?;
        if auto && self.store.settings()?.tamma_ai_enabled && self.entitled() {
            match self.register_device(RegisterParams::default()).await {
                Ok(_) => out = self.status()?,
                Err(BrainClientError::ConsentRequired) => {}
                Err(e) => {
                    out["auto_register_error"] = json!(e.stable_code());
                }
            }
        }
        Ok(out)
    }

    /// `brain.auth.enroll_test_seat`: signs an owner-made test seat in on this device without a
    /// browser. The device key never leaves this machine: the portal binds the seat to it after
    /// a proof signed with it over the one-time code. The seat then refreshes like a browser
    /// sign-in (with a key proof on every refresh). When Tamma AI is ON and the seat includes
    /// it, the device is registered with the Brain, as after a browser sign-in.
    ///
    /// The code, seat value and refresh value are never returned, logged or written to events.
    pub async fn enroll_test_seat(&self, mut p: EnrollTestSeatParams) -> BrainResult<Value> {
        // Enrolling would replace the other computer's sign-in (same device id).
        self.refuse_if_borrowed()?;
        let code = zeroize::Zeroizing::new(std::mem::take(&mut p.enrollment_code));
        if !crate::auth_flow::is_enrollment_code(code.trim()) {
            return Err(BrainClientError::Invalid(
                "the enrollment code is not valid".into(),
            ));
        }
        let label = valid_label(p.label.take())?;
        drop(p);
        let (auth_url, _) = self.auth_url()?;
        let (mut brain_origin, brain_source) = self.brain_url()?;
        let auth = DeviceAuthClient::new(self.http.clone(), auth_url);
        // A pending browser sign-in would race this one.
        if let Ok(mut slot) = self.login.lock() {
            if let Some(old) = slot.take() {
                old.cancel.cancel();
            }
        }
        let device = self.device.current()?;
        let mut seat = match auth
            .enroll_test_seat(code.trim(), &device, label.as_deref())
            .await
        {
            // `409`: this device id was revoked or is bound to another key. The code is still
            // unused: retry once with a fresh device identity.
            Err(BrainClientError::Api { status: 409, .. }) => {
                let next = self.device.rotate()?;
                let _ = self.store.set_device_registered(false);
                tracing::info!(
                    old_device_id = %device.device_id(),
                    new_device_id = %next.device_id(),
                    "device identity rotated after an enrollment refusal; retrying once"
                );
                auth.enroll_test_seat(code.trim(), &next, label.as_deref())
                    .await
            }
            other => other,
        }
        .map_err(|e| match e {
            // The code is unknown, used, expired or replaced, or its seat was revoked.
            BrainClientError::Api { status: 400, .. } => BrainClientError::Invalid(
                "the enrollment code was refused (unknown, used, expired or revoked)".into(),
            ),
            BrainClientError::Api { status: 401, .. } => BrainClientError::Invalid(
                "the identity portal refused this device's key proof".into(),
            ),
            e => e,
        })?;
        drop(code);
        let seat_value = zeroize::Zeroizing::new(std::mem::take(&mut seat.seat_jwt));
        let refresh_value = zeroize::Zeroizing::new(std::mem::take(&mut seat.refresh_token));
        if !crate::auth_flow::valid_opaque(&seat_value)
            || !crate::auth_flow::valid_opaque(&refresh_value)
        {
            return Err(BrainClientError::Protocol(
                "test-seats/enroll: malformed sign-in values".into(),
            ));
        }
        if let Some(raw) = seat.brain_url.as_deref() {
            match validate_brain_url(raw, self.cfg.http.allow_insecure_http) {
                Ok(n) if n != brain_origin && brain_source == "config" => {
                    self.cancel_all();
                    self.store.set_url(&n)?;
                    brain_origin = n;
                }
                Ok(_) => {}
                Err(_) => tracing::warn!("ignoring an invalid brain_url from the identity portal"),
            }
        }
        // Another seat: its GitHub state is forgotten before the new session is saved.
        let previous = self.session.load_any().ok().flatten();
        if crate::github_app::seat_changed(previous.as_ref(), &brain_origin, &seat_value) {
            self.store.gh_reset()?;
            self.catalog_epoch
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.store.clear_catalog()?;
        }
        drop(previous);
        {
            let _guard = self.refresh_lock.lock().await;
            self.session.save_session(&SeatSession {
                brain_origin,
                auth_origin: Some(auth.base_url().to_owned()),
                seat_jwt: seat_value.clone(),
                refresh_token: Some(refresh_value),
                expires_at_ms: Some(seat.expires_at_ms),
                seat_tier: Some(seat.seat_tier),
                tamma_ai_enabled: Some(seat.tamma_ai_enabled),
                email: None,
            })?;
        }
        self.seat_changed();
        self.store
            .set_seat_tier(unverified_seat_tier(&seat_value).unwrap_or(seat.seat_tier))?;
        self.store.set_device_registered(false)?;
        drop(seat_value);
        tracing::info!(
            seat_tier = seat.seat_tier.as_str(),
            "test seat enrolled on this device"
        );
        let mut out = self.status()?;
        if seat.tamma_ai_enabled
            && self.store.settings()?.tamma_ai_enabled
            && self.store.workflow_consent()?
        {
            match self.register_device(RegisterParams::default()).await {
                Ok(_) => out = self.status()?,
                Err(BrainClientError::ConsentRequired) => {}
                Err(e) => out["auto_register_error"] = json!(e.stable_code()),
            }
        }
        out["test_seat"] = json!(true);
        Ok(out)
    }

    /// `brain.auth.clear_session`.
    pub fn clear_session(&self) -> BrainResult<Value> {
        self.cancel_all();
        let existed = self.session.clear()?;
        self.store.set_device_registered(false)?;
        self.store.set_seat_tier(SeatTier::Free)?;
        self.catalog_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.store.clear_catalog()?;
        self.store.gh_reset()?;
        self.seat_changed();
        let mut v = self.status()?;
        v["cleared"] = json!(existed);
        Ok(v)
    }

    /// `brain.device.register` (`POST /v1/devices/register`, or `/v1/lite/devices/register`
    /// for a paid seat that chose Lite).
    pub async fn register_device(&self, p: RegisterParams) -> BrainResult<Value> {
        self.require_enabled()?;
        if !self.store.workflow_consent()? {
            return Err(BrainClientError::ConsentRequired);
        }
        let label = valid_label(p.label)?;
        let client = self.client()?;
        let route = client.route().await?;
        let resp = client.register_and_record(route, label).await?;
        Ok(json!({
            "device_id": resp.device_id,
            "key_thumbprint": resp.key_thumbprint,
            "registered_at_ms": resp.registered_at_ms,
            "device_registered": true,
            "engine": route.engine(),
        }))
    }

    /// `brain.device.revoke` (`POST /v1/devices/revoke`), defaulting to this device.
    pub async fn revoke_device(&self, p: RevokeParams) -> BrainResult<Value> {
        // Revoking would tombstone the other computer's device.
        self.refuse_if_borrowed()?;
        self.require_enabled()?;
        let device = self.device.current()?;
        let target = match p.device_id {
            Some(d) => {
                let d = d.trim().to_owned();
                if !is_id(&d) {
                    return Err(BrainClientError::Invalid("invalid device_id".into()));
                }
                d
            }
            None => device.device_id().to_owned(),
        };
        let resp = self.client()?.revoke_device(&target).await?;
        let own = target == device.device_id();
        if own {
            self.cancel_all();
            self.store.set_device_registered(false)?;
            // This computer can no longer use the seat: its GitHub updates stop.
            self.store.gh_reset()?;
        }
        Ok(json!({"device_id": target, "revoked": resp.revoked, "this_device": own}))
    }

    /// `brain.run.start`. Free mode fails here with `ENTITLEMENT.TAMMA_AI_REQUIRED` before any
    /// request is built (zero network I/O).
    pub async fn run_start(&self, p: RunStartParams) -> BrainResult<Value> {
        self.run_with_executor(
            p,
            self.executor(),
            None,
            self.standalone_finished.clone(),
            None,
        )
        .await
    }

    /// Starts a run with a workflow-backed executor and lifecycle callbacks (`on_started` runs
    /// before the driver spawns with `(run_id, delivers_changes)`; `on_finish` runs when the
    /// driver ends with `(run_id, outcome_status)`). Used when `brain.run.start` executes
    /// through a real `WorkflowRow`.
    pub async fn run_in_workflow(
        &self,
        p: RunStartParams,
        exec: Arc<dyn ExactCallExecutor>,
        on_started: Option<RunStartedObserver>,
        on_finish: Option<LocalRunObserver>,
    ) -> BrainResult<Value> {
        self.run_with_executor(p, exec, on_started, on_finish, None)
            .await
    }

    fn catalog_cache_key(&self, engine: Engine) -> BrainResult<String> {
        let (origin, _) = self.brain_url()?;
        let session = self
            .current_session()?
            .ok_or(BrainClientError::NotSignedIn)?;
        let seat_id = crate::github_app::seat_key(&origin, &session.seat_jwt)
            .or_else(|| crate::device::unverified_seat_subject(&session.seat_jwt))
            .unwrap_or_else(|| crate::device::sha256_hex(session.seat_jwt.as_bytes()));
        let seat_hash = &crate::device::sha256_hex(seat_id.as_bytes())[..16];
        Ok(format!("{origin}::{}::{seat_hash}", engine.as_str()))
    }

    /// Cached playbook catalog for the active Brain origin, engine, and signed-in seat
    /// (zero network I/O).
    pub fn cached_workflow_catalog(&self) -> BrainResult<Option<WorkflowCatalogResponse>> {
        let Some(engine) = self.active_engine()? else {
            return Ok(None);
        };
        let key = match self.catalog_cache_key(engine) {
            Ok(k) => k,
            Err(BrainClientError::NotSignedIn | BrainClientError::KeychainUnavailable) => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        Ok(self.store.cached_catalog(&key)?.map(|c| c.catalog))
    }

    /// Fetches the server's playbook catalog using `If-None-Match` against the local cache.
    ///
    /// * `Ok(Some(catalog))`: fresh (`200`), still current (`304`), or cached fallback on a
    ///   transient transport/availability failure (never on auth failures).
    /// * `Ok(None)`: server returned `404` (clears any stale cached entry for this key).
    /// * `Err(_)`: failed to fetch with no usable transient fallback, or the seat changed
    ///   while the request was in flight.
    pub async fn workflow_catalog(&self) -> BrainResult<Option<WorkflowCatalogResponse>> {
        self.check_can_run()?;
        let epoch_before = self.catalog_epoch.load(std::sync::atomic::Ordering::SeqCst);
        let client = self.client()?;
        let route = client.route().await?;
        let key = self.catalog_cache_key(route.engine())?;
        let cached = self.store.cached_catalog(&key)?;
        let etag = cached.as_ref().and_then(|c| c.etag.as_deref());
        let fetched = client.workflow_catalog_on(route, etag).await;
        let same_seat = self.catalog_epoch.load(std::sync::atomic::Ordering::SeqCst)
            == epoch_before
            && self.catalog_cache_key(route.engine()).ok().as_deref() == Some(key.as_str());
        if !same_seat {
            return Err(BrainClientError::Cancelled);
        }
        match fetched {
            Ok(CatalogFetch::Updated { catalog, etag }) => {
                self.store.save_catalog(&key, etag.as_deref(), &catalog)?;
                Ok(Some(catalog))
            }
            Ok(CatalogFetch::NotModified) => Ok(cached.map(|c| c.catalog)),
            Ok(CatalogFetch::NotSupported) => {
                self.store.delete_catalog(&key)?;
                Ok(None)
            }
            Err(e) => {
                let transient = matches!(e, BrainClientError::Transport(_)) || e.is_transient();
                if transient {
                    if let Some(c) = cached {
                        tracing::debug!(
                            code = %e.stable_code(),
                            "playbook catalog fetch failed transiently; using cached catalog"
                        );
                        return Ok(Some(c.catalog));
                    }
                }
                Err(e)
            }
        }
    }

    /// `brain.catalog`: returns the current playbook catalog (refreshing when `refresh` is
    /// true, or returning cached / fetching if uncached).
    pub async fn catalog_rpc(&self, refresh: bool) -> BrainResult<Value> {
        let catalog = if refresh {
            self.workflow_catalog().await?
        } else {
            match self.cached_workflow_catalog()? {
                Some(c) => Some(c),
                None => self.workflow_catalog().await?,
            }
        };
        match catalog {
            Some(c) => Ok(json!({
                "available": true,
                "protocol_version": c.protocol_version,
                "pack_version": c.pack_version,
                "workflows": c.workflows,
            })),
            None => Ok(json!({
                "available": false,
                "workflows": [],
            })),
        }
    }

    pub async fn run_from_chat(
        &self,
        p: RunStartParams,
        exec: Arc<dyn ExactCallExecutor>,
    ) -> BrainResult<Value> {
        self.run_with_executor(p, exec, None, None, None).await
    }

    /// [`Self::run_from_chat`] with a pre-drive gate/binding callback that runs after start
    /// and before the first directive executes.
    pub async fn run_from_chat_gated(
        &self,
        p: RunStartParams,
        exec: Arc<dyn ExactCallExecutor>,
        on_started: Option<RunStartedObserver>,
    ) -> BrainResult<Value> {
        self.run_with_executor(p, exec, on_started, None, None)
            .await
    }

    /// Starts the workflow a finished `desktop-requirements` run named next
    /// (`desktop-issue-cycle`) with the same run context, on protocol v2. It starts on the full
    /// Brain, where the requirements run was, also after the seat chose Lite for new runs.
    pub async fn run_in_context(
        &self,
        p: RunStartParams,
        context: crate::protocol::RunContext,
        exec: Arc<dyn ExactCallExecutor>,
    ) -> BrainResult<Value> {
        self.run_with_executor(p, exec, None, None, Some(context))
            .await
    }

    /// [`Self::run_in_context`] with a pre-drive gate/binding callback.
    pub async fn run_in_context_gated(
        &self,
        p: RunStartParams,
        context: crate::protocol::RunContext,
        exec: Arc<dyn ExactCallExecutor>,
        on_started: Option<RunStartedObserver>,
    ) -> BrainResult<Value> {
        self.run_with_executor(p, exec, on_started, None, Some(context))
            .await
    }

    /// Fails exactly as `brain.run.start` would before contacting Tamma AI: free mode, signed
    /// out, this device not registered, or the notice not accepted (zero network I/O).
    pub fn check_can_run(&self) -> BrainResult<()> {
        self.check_ready(|s| s.registered_for(s.route()))
    }

    /// [`Self::check_can_run`] for a call that only `engine` serves (`desktop-requirements`
    /// and GitHub updates are the full Brain's, also after the seat chose Lite for new runs),
    /// or for a later call of a run that engine sealed.
    pub fn check_can_use(&self, engine: Engine) -> BrainResult<()> {
        self.check_ready(|s| s.registered_on(engine))
    }

    /// [`Self::check_can_run`] for a later call of the run sealed by `run_token`: the engine
    /// that sealed it must know this device (either engine when the token doesn't say).
    pub(crate) fn check_can_continue(&self, run_token: Option<&str>) -> BrainResult<()> {
        match run_token.and_then(token_engine) {
            Some(engine) => self.check_can_use(engine),
            None => {
                self.check_ready(|s| s.registered_on(Engine::Full) || s.registered_on(Engine::Lite))
            }
        }
    }

    fn check_ready(
        &self,
        registered: impl Fn(&crate::store::BrainSettings) -> bool,
    ) -> BrainResult<()> {
        self.require_enabled()?;
        // A locked keychain is said as such, not as "signed out".
        if self.current_session()?.is_none() {
            return Err(BrainClientError::NotSignedIn);
        }
        if !registered(&self.store.settings()?) {
            return Err(BrainClientError::DeviceNotRegistered);
        }
        if !self.store.workflow_consent()? {
            return Err(BrainClientError::ConsentRequired);
        }
        Ok(())
    }

    async fn run_with_executor(
        &self,
        p: RunStartParams,
        exec: Arc<dyn ExactCallExecutor>,
        on_started: Option<RunStartedObserver>,
        observer: Option<LocalRunObserver>,
        context: Option<crate::protocol::RunContext>,
    ) -> BrainResult<Value> {
        // A hand-off continues a full-Brain run there.
        let pinned = context.is_some().then_some(Route::Full);
        match pinned {
            Some(route) => self.check_can_use(route.engine())?,
            None => self.check_can_run()?,
        }
        let workflow_id = p.workflow_id.trim().to_owned();
        let raw_issue = IssueContext {
            title: scrub_request_text(p.issue.title.trim()),
            summary: scrub_request_text(&p.issue.summary.unwrap_or_default()),
            labels: p
                .issue
                .labels
                .unwrap_or_default()
                .iter()
                .map(|l| scrub_request_text(l))
                .collect(),
            language: None,
        };
        let issue = if workflow_id == DESKTOP_TRIAGE_WORKFLOW_ID {
            sanitize_desktop_triage_issue(&raw_issue)
        } else {
            raw_issue
        };
        let req = StartRunRequest {
            workflow_id,
            issue,
            client_request_id: p.client_request_id,
            protocol_version: context
                .as_ref()
                .map(|_| crate::protocol::PROTOCOL_VERSION_V2.to_owned()),
            run_context: context,
            capabilities: None,
            follow_up_of: None,
            client_facts: None,
            inputs: p.inputs,
        };
        let req = StartRunRequest {
            capabilities: crate::protocol::capabilities_for(req.protocol_version.as_deref()),
            ..req
        };
        crate::client::validate_start(&req)?;
        let cancel = self.shutdown.child_token();
        let driver = RemoteRunDriver::new(self.client()?, self.store.clone(), exec, cancel.clone())
            .with_retry(self.cfg.retry)
            .with_human_waits(self.waits.clone())
            .with_event_poll(self.cfg.event_poll)
            .with_stopping(self.shutdown.clone());
        let (started, inserted, route) = match pinned {
            Some(route) => driver
                .start_on(route, &req)
                .await
                .map(|(s, i)| (s, i, route))?,
            None => driver.start_routed(&req).await?,
        };
        // Also on a replay: the event is recorded once per run (a crash between the start and
        // the record is mended by the retry).
        self.report_engine(&req.workflow_id, route, &started.run_id, &started.run_token);
        if let Some(cb) = &on_started {
            if let Err(e) = cb(&started.run_id, started.delivers_changes) {
                let _ = self.store.update_run(
                    &started.run_id,
                    &RunUpdate {
                        status: Some(status::CANCELLED),
                        last_error_code: Some(&e.stable_code()),
                        ..Default::default()
                    },
                );
                if let Ok(client) = self.client() {
                    let _ = client
                        .cancel_run(&crate::protocol::CancelRunRequest {
                            run_token: started.run_token.clone(),
                        })
                        .await;
                }
                return Err(e);
            }
        }
        if !inserted {
            // Server replay of client_request_id. Never reset the local receipt or
            // execute the first directive again after a restart or a concurrent retry.
            return self.run_status(RunIdParams {
                run_id: started.run_id,
            });
        }
        let run_id = started.run_id.clone();
        let (pack_version, workflow_version, delivers_changes) = (
            started.pack_version.clone(),
            started.workflow_version.clone(),
            started.delivers_changes,
        );
        if let Ok(mut a) = self.active.lock() {
            a.insert(run_id.clone(), cancel);
        }
        let active = self.active.clone();
        let id = run_id.clone();
        let (store, client) = (self.store.clone(), self.client()?);
        let handle = self.tasks.spawn(async move {
            let outcome = driver
                .drive(id.clone(), started.run_token, started.directive, 0)
                .await;
            send_pending_cancel(&store, &client, &id).await;
            if let Some(observer) = observer {
                observer(&id, outcome.status());
            }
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
        let mut out = json!({
            "run_id": run_id,
            "status": status::RUNNING,
            "workflow_id": req.workflow_id,
            "pack_version": pack_version,
            "workflow_version": workflow_version,
        });
        if let Some(dc) = delivers_changes {
            out["delivers_changes"] = json!(dc);
        }
        Ok(out)
    }

    /// Picks up again a root run that Tamma's stop or restart left `interrupted`, from where the
    /// cell says it is: its open question (shown again as the cell lists it), or the step it is
    /// at (run again with what this computer already has). Steps the run finished are never run
    /// again: the cell gives back only the current one.
    ///
    /// A run is driven once: a run already being driven (or picked up by another call) is
    /// [`ResumeOutcome::AlreadyDriven`] and nothing else happens. A run the cell cannot resume
    /// (it waits on child runs, the cell no longer has it, the seat cannot continue it) is
    /// [`ResumeOutcome::NotResumable`] and stays `interrupted`. A wait that expired while Tamma
    /// was stopped ends the run as the cell ended it. A run whose history the cell lost is
    /// [`ResumeOutcome::Escalated`]: the person is asked.
    pub async fn resume_run(
        &self,
        run_id: &str,
        exec: Arc<dyn ExactCallExecutor>,
    ) -> BrainResult<ResumeOutcome> {
        let cancel = self.shutdown.child_token();
        {
            let mut a = self
                .active
                .lock()
                .map_err(|_| BrainClientError::Local("active runs lock poisoned".into()))?;
            // Stopping first: a run another try drives is stopping too, and is left to the
            // restart, never said to go on.
            if self.shutdown.is_cancelled() {
                return Ok(ResumeOutcome::Stopping);
            }
            if a.contains_key(run_id) {
                return Ok(ResumeOutcome::AlreadyDriven);
            }
            a.insert(run_id.to_owned(), cancel.clone());
        }
        let release = || {
            if let Ok(mut a) = self.active.lock() {
                a.remove(run_id);
            }
        };
        let picked = self.resume_decision(run_id).await;
        let (client, token, decision, listed) = match picked {
            _ if self.shutdown.is_cancelled() => {
                release();
                return Ok(ResumeOutcome::Stopping);
            }
            Ok(Pick::Go {
                client,
                token,
                decision,
                listed,
            }) => (*client, token, *decision, listed),
            Ok(Pick::Not) => {
                release();
                return Ok(ResumeOutcome::NotResumable);
            }
            // Lists it cannot read would fail the run at its first step: it fails here
            // instead, before anything says it went on.
            Ok(Pick::Unreadable) => {
                let code = BrainClientError::Local(String::new()).stable_code();
                let failed = self.store.update_run(
                    run_id,
                    &RunUpdate {
                        status: Some(status::FAILED),
                        last_error_code: Some(&code),
                        ..Default::default()
                    },
                );
                release();
                failed?;
                return Ok(ResumeOutcome::NotResumable);
            }
            // Neither redone nor skipped: the person is asked how it goes on.
            Ok(Pick::Escalate(code)) => {
                let asked = self.escalate_at_resume(run_id, code);
                release();
                asked?;
                return Ok(ResumeOutcome::Escalated(code));
            }
            Ok(Pick::Later) => {
                release();
                return Ok(ResumeOutcome::Retry);
            }
            Ok(Pick::CellLater) => {
                release();
                return Ok(ResumeOutcome::CellUnavailable);
            }
            Ok(Pick::FailedHere) => {
                release();
                return Ok(ResumeOutcome::FailedHere);
            }
            Err(e) => {
                release();
                return Err(e);
            }
        };
        // A run the cell had already ended (engine 21 answers a resume with its ending, tamma
        // #874) ends here the same way, and does not go on.
        let finished = matches!(
            decision,
            Decision::Halt(_)
                | Decision::Complete(_)
                | Decision::NotDelivered(_)
                | Decision::Escalate(_)
        );
        // What the run had reached on this computer comes back before it goes on: a run the
        // cell ended needs none of it (nothing is made again, nothing is said about it). What
        // cannot be read now is never gone on without: the run waits to be tried again. What
        // was read and cannot be used never will be: the person is asked.
        if !finished {
            match exec.resuming(run_id) {
                Ok(()) => {}
                Err(crate::driver::NotRestored::Unreadable) => {
                    tracing::warn!(
                        run_id,
                        "a brain run waits to go on: what it had reached cannot be read"
                    );
                    release();
                    return Ok(ResumeOutcome::Retry);
                }
                Err(crate::driver::NotRestored::Unusable(code)) => {
                    tracing::warn!(
                        run_id,
                        code,
                        "a brain run cannot go on: what it had reached cannot be used"
                    );
                    let asked = self.escalate_at_resume(run_id, code);
                    release();
                    asked?;
                    return Ok(ResumeOutcome::Escalated(code));
                }
            }
        }
        // The open list carries no locked plan: an approval shown again from it cannot be
        // checked against one, so it can only be declined. A wait the cell gave again itself
        // (`respond {resume_state}`) is whole, and is checked as it was the first time.
        let unchecked = match &decision {
            Decision::AwaitHuman(w)
                if listed
                    && matches!(
                        w.kind,
                        HumanWaitKind::PlanDecision | HumanWaitKind::ActionApproval
                    ) =>
            {
                Some(w.wait_id.clone())
            }
            _ => None,
        };
        let ended = match &decision {
            Decision::Halt(h) => Some(h.code),
            _ => None,
        };
        let resumed_status = match &decision {
            Decision::AwaitHuman(_) => status::AWAITING_HUMAN,
            _ => status::RUNNING,
        };
        if let Err(e) = self.store.update_run(
            run_id,
            &RunUpdate {
                status: Some(resumed_status),
                run_token: Some(&token),
                clear_error: true,
                ..Default::default()
            },
        ) {
            release();
            return Err(e);
        }
        let driver = RemoteRunDriver::new(client.clone(), self.store.clone(), exec, cancel)
            .with_retry(self.cfg.retry)
            .with_human_waits(self.waits.clone())
            .with_event_poll(self.cfg.event_poll)
            .with_stopping(self.shutdown.clone())
            .with_unchecked_wait(unchecked);
        let active = self.active.clone();
        let id = run_id.to_owned();
        let store = self.store.clone();
        self.tasks.spawn(async move {
            let outcome = driver.drive_from(id.clone(), token, decision, 0).await;
            send_pending_cancel(&store, &client, &id).await;
            if let Ok(mut a) = active.lock() {
                a.remove(&id);
            }
            outcome
        });
        Ok(match ended {
            Some(code) => ResumeOutcome::Ended(code),
            None if finished => ResumeOutcome::Finished,
            None => {
                tracing::info!(run_id, "brain run picked up again after a restart");
                ResumeOutcome::Resumed
            }
        })
    }

    /// Asks the person about `run_id`, for `code`, at its resume: its local state says so,
    /// and the stop's own code goes (an escalated run that kept it would read as failed).
    fn escalate_at_resume(&self, run_id: &str, code: &str) -> BrainResult<()> {
        self.store.update_run(
            run_id,
            &RunUpdate {
                status: Some(status::ESCALATED),
                escalation: Some((code, "")),
                clear_error: true,
                ..Default::default()
            },
        )
    }

    /// The token and decision to go on with for an `interrupted` root run: [`Pick::Not`] when
    /// it cannot go on here for good, [`Pick::Later`] when only this computer can put right
    /// what stops it (signed out, the data notice, a locked keychain, a refused seat),
    /// [`Pick::CellLater`] when the cell could not answer now, and [`Pick::Escalate`] when the
    /// person must say how it goes on (see [`failed_try`]).
    async fn resume_decision(&self, run_id: &str) -> BrainResult<Pick> {
        let Some(record) = self.store.run(run_id)? else {
            return Ok(Pick::Not);
        };
        let Some(token) = record.run_token.clone() else {
            return Ok(Pick::Not);
        };
        if record.status != status::INTERRUPTED || record.depth != 0 || record.cancel_pending {
            return Ok(Pick::Not);
        }
        // A store that cannot be read now is tried again; lists that cannot be read never.
        if !crate::driver::ForEachLists::readable(&self.store, run_id)? {
            return Ok(Pick::Unreadable);
        }
        if let Err(e) = self.check_can_continue(Some(&token)) {
            tracing::info!(run_id, error_code = %e.stable_code(), "a brain run waits to go on");
            return Ok(Pick::Later);
        }
        let client = self.client()?;
        let go = |token: String, decision: Decision, listed: bool| Pick::Go {
            client: Box::new(client.clone()),
            token,
            decision: Box::new(decision),
            listed,
        };
        // What the cell says the run waits for. Lite (and an older cell) has no such list
        // (404): the run then resumes at its step, and the cell refuses that for a run that
        // waits.
        let listed = match client
            .active_runs(&crate::protocol::ActiveRunsRequest::default())
            .await
        {
            Ok(r) => Some(r.runs.into_iter().find(|r| r.run_id == run_id)),
            Err(e) if e.http_status() == Some(404) => None,
            Err(e) => {
                tracing::info!(run_id, error_code = %e.stable_code(), "a brain run waits to go on");
                return Ok(failed_try(&e));
            }
        };
        match listed {
            Some(Some(run)) => match (run.waiting_for, run.wait) {
                (WaitingFor::Human, Some(wait)) => Ok(go(
                    token,
                    Decision::AwaitHuman(resumed_wait(wait, record.step_seq)),
                    true,
                )),
                (WaitingFor::Step, _) => {
                    match self.resume_at_step(&client, run_id, token.clone()).await? {
                        AtStep::Picked(picked) => Ok(picked),
                        AtStep::Refused => Ok(Pick::Not),
                        AtStep::Finished => Ok(self.ended_here(&client, token, true).await),
                    }
                }
                // A run at its children's fan-in, or a listed wait without its question.
                _ => Ok(Pick::Not),
            },
            // Not listed: the gateway leaves out a run it cannot read, so this is no ending.
            // Ask the run itself; only when the cell refuses that does its own ending decide.
            Some(None) => match self.resume_at_step(&client, run_id, token.clone()).await? {
                AtStep::Picked(picked) => Ok(picked),
                AtStep::Refused => Ok(self.ended_here(&client, token, false).await),
                AtStep::Finished => Ok(self.ended_here(&client, token, true).await),
            },
            None => match self.resume_at_step(&client, run_id, token.clone()).await? {
                AtStep::Picked(picked) => Ok(picked),
                AtStep::Refused => Ok(Pick::Not),
                AtStep::Finished => Ok(self.ended_here(&client, token, true).await),
            },
        }
    }

    /// What the run's events say of a run the cell refused to resume: its ending (an expired
    /// wait or run, a halt) ends it here the same way; an ending this computer cannot end it
    /// with, or a history that lost it, asks the person. A run the cell said `finished` is
    /// never started afresh: with no ending in its events the person is asked too.
    async fn ended_here(
        &self,
        client: &RemoteWorkflowBrain,
        token: String,
        finished: bool,
    ) -> Pick {
        match self.ended_on_cell(client, &token).await {
            Ok(OnCell::Ended(halt)) => Pick::Go {
                client: Box::new(client.clone()),
                token,
                decision: Box::new(Decision::Halt(halt)),
                listed: false,
            },
            Ok(OnCell::EndedOtherwise) => Pick::Escalate(ENDED_ON_CELL),
            Ok(OnCell::NotEnded) if finished => Pick::Escalate(ENDED_ON_CELL),
            Ok(OnCell::NotEnded) => Pick::Not,
            Ok(OnCell::CannotTell) => Pick::Escalate(HISTORY_INCOMPLETE),
            Err(()) => Pick::CellLater,
        }
    }

    /// `respond {run_token, resume_state: interrupted}`: where the run is. On Lite that is its
    /// open wait shown again exactly as the cell sends it (binds, deadline and marks), with the
    /// same token, or its step given again. Engine 21 answers a finished run with its ending.
    /// The cell's refusals that say it has no run to resume here (a Full cell's run that waits,
    /// a token the run moved on from or that expired, a run it does not know) are
    /// [`AtStep::Refused`], a run it says finished [`AtStep::Finished`]; any other failure is
    /// [`failed_try`].
    async fn resume_at_step(
        &self,
        client: &RemoteWorkflowBrain,
        run_id: &str,
        token: String,
    ) -> BrainResult<AtStep> {
        let req = crate::protocol::RespondRequest {
            run_token: token,
            wait_id: None,
            choice: None,
            answer: None,
            answered_by: None,
            reason_code: None,
            resume_state: Some(crate::protocol::ResumeState::Interrupted),
            client_request_id: None,
        };
        match client.respond(&req).await {
            Ok(resp) => {
                if resp.ended_by_cell {
                    tracing::info!(run_id, "the cell had ended the brain run itself");
                }
                // The cell may have moved the run to a new token: kept at once, before anything
                // that can stop this try (a shutdown included), so the next try asks with the
                // token the cell knows. One that cannot be kept is never gone on with.
                if let Err(e) = self.store.update_run(
                    run_id,
                    &RunUpdate {
                        run_token: Some(&resp.run_token),
                        ..Default::default()
                    },
                ) {
                    tracing::warn!(
                        run_id,
                        code = %e.stable_code(),
                        "could not keep the brain run's new token"
                    );
                    return Ok(AtStep::Picked(Pick::Escalate(RUN_TOKEN_NOT_KEPT)));
                }
                Ok(AtStep::Picked(Pick::Go {
                    client: Box::new(client.clone()),
                    token: resp.run_token,
                    decision: Box::new(resp.decision),
                    listed: false,
                }))
            }
            Err(e) => {
                tracing::info!(
                    run_id,
                    error_code = %e.stable_code(),
                    "the cell did not resume the brain run"
                );
                if e.code() == Some(ErrorCode::InstanceFinished) {
                    return Ok(AtStep::Finished);
                }
                let refused = matches!(
                    e.code(),
                    Some(
                        ErrorCode::Conflict
                            | ErrorCode::UnknownInstance
                            | ErrorCode::NotFound
                            | ErrorCode::StaleStep
                            | ErrorCode::RunTokenExpired
                    )
                ) || matches!(e.http_status(), Some(404 | 409));
                Ok(if refused {
                    AtStep::Refused
                } else {
                    AtStep::Picked(failed_try(&e))
                })
            }
        }
    }

    /// How the cell ended a run it refused to resume, from its events: any `run.finished` is
    /// an ending. One the cell made that this computer can end the run with too (an expired
    /// wait or run, a spent step budget, a policy stop, a cancel) is followed here; any other
    /// is [`OnCell::EndedOtherwise`]. `Err(())`: the cell could not answer now (see
    /// [`BrainClientError::cell_may_answer_later`]); any other refusal (a 4xx, such as a Full
    /// cell's `401 run_token_expired`) is the cell's answer that it has no such ending.
    async fn ended_on_cell(&self, client: &RemoteWorkflowBrain, token: &str) -> Result<OnCell, ()> {
        let page = match client
            .run_events(&RunEventsRequest {
                run_token: token.to_owned(),
                after_seq: 0,
            })
            .await
        {
            Ok(page) => page,
            Err(e) if e.cell_may_answer_later() => return Err(()),
            // The cell no longer knows the run, or refuses its events: nothing to follow.
            Err(_) => return Ok(OnCell::NotEnded),
        };
        let Some(finished) = page
            .events
            .iter()
            .rev()
            .find(|e| e.kind == crate::protocol::event_kind::RUN_FINISHED)
        else {
            // What is missing may be how it ended: never read as "not ended".
            return Ok(if page.history_incomplete {
                OnCell::CannotTell
            } else {
                OnCell::NotEnded
            });
        };
        let (code, message) = match finished.outcome.as_deref() {
            Some("wait_expired") => (
                HaltCode::WaitExpired,
                "Nobody answered before the wait expired.",
            ),
            Some("run_expired") => (HaltCode::RunExpired, "The run ran past its time limit."),
            Some("step_budget_exhausted") => (
                HaltCode::StepBudgetExhausted,
                "The run used all the steps it may take.",
            ),
            Some("policy_violation") => (
                HaltCode::PolicyViolation,
                "The run broke a rule it runs under.",
            ),
            Some("cancelled") => (HaltCode::Cancelled, "The run was cancelled."),
            _ => return Ok(OnCell::EndedOtherwise),
        };
        Ok(OnCell::Ended(HaltReason {
            code,
            message: message.into(),
        }))
    }

    fn run_json(&self, r: &RunRecord) -> Value {
        // `RunRecord` holds only scalars, so this is always an object.
        let mut v = serde_json::to_value(r).unwrap_or_default();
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
        v["has_waiting_descendant"] = json!(self.has_waiting_descendant(&r.run_id));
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

    /// Walks `parent_run_id` up to the root run id, returning `None` when `run_id` is already
    /// a root (or unknown). Bounded so corrupted parent cycles cannot loop.
    fn root_run_id(&self, run_id: &str) -> Option<String> {
        let mut cur = run_id.to_owned();
        for _ in 0..=limits::MAX_WORKFLOW_DEPTH {
            let Some(parent) = self
                .store
                .run(&cur)
                .ok()
                .flatten()
                .and_then(|r| r.parent_run_id)
            else {
                break;
            };
            if parent == cur {
                break;
            }
            cur = parent;
        }
        (cur != run_id).then_some(cur)
    }

    fn attach_root_ids(
        &self,
        pending: Vec<crate::driver::PendingHuman>,
    ) -> Vec<crate::driver::PendingHuman> {
        pending
            .into_iter()
            .map(|w| {
                let root = self.root_run_id(&w.run_id);
                w.with_root_run_id(root)
            })
            .collect()
    }

    /// Returns true when `run_id` has `ancestor_id` in its `parent_run_id` chain.
    /// Bounded by `MAX_WORKFLOW_DEPTH` so corrupted parent cycles cannot loop.
    fn is_descendant_of(&self, run_id: &str, ancestor_id: &str) -> bool {
        if run_id == ancestor_id {
            return false;
        }
        let mut cur = run_id.to_owned();
        for _ in 0..=limits::MAX_WORKFLOW_DEPTH {
            let Some(parent) = self
                .store
                .run(&cur)
                .ok()
                .flatten()
                .and_then(|r| r.parent_run_id)
            else {
                return false;
            };
            if parent == ancestor_id {
                return true;
            }
            if parent == cur {
                return false;
            }
            cur = parent;
        }
        false
    }

    /// True when any descendant of `root_id` currently awaits a human answer — either via a live
    /// in-memory wait or a persisted descendant row in `awaiting_human`.
    fn has_waiting_descendant(&self, root_id: &str) -> bool {
        if self
            .waits
            .all()
            .iter()
            .any(|w| self.is_descendant_of(&w.run_id, root_id))
        {
            return true;
        }
        let mut seen = std::collections::HashSet::new();
        seen.insert(root_id.to_owned());
        let mut frontier = vec![root_id.to_owned()];
        for _ in 0..=limits::MAX_WORKFLOW_DEPTH {
            if frontier.is_empty() {
                break;
            }
            let mut next = Vec::new();
            for parent in frontier {
                let Ok(children) = self.store.runs(100, Some(&parent)) else {
                    continue;
                };
                for child in children {
                    if child.status == status::AWAITING_HUMAN {
                        return true;
                    }
                    if seen.insert(child.run_id.clone()) {
                        next.push(child.run_id);
                    }
                }
            }
            frontier = next;
        }
        false
    }

    /// `brain.run.pending`: the questions and approvals a run (or any descendant run) is
    /// waiting on, or those of every paused run. Memory only; never stored.
    pub fn run_pending(&self, p: RunPendingParams) -> BrainResult<Value> {
        let Some(run_id) = p.run_id else {
            let pending = self.attach_root_ids(self.waits.all());
            return Ok(json!({"count": pending.len(), "pending": pending}));
        };
        let r = self
            .store
            .run(&run_id)?
            .ok_or_else(|| BrainClientError::NotFound(format!("brain run `{run_id}`")))?;
        let matching: Vec<_> = self
            .waits
            .all()
            .into_iter()
            .filter(|w| w.run_id == r.run_id || self.is_descendant_of(&w.run_id, &r.run_id))
            .collect();
        let pending = self.attach_root_ids(matching);
        Ok(json!({
            "run_id": r.run_id,
            "status": r.status,
            "count": pending.len(),
            "pending": pending,
        }))
    }

    /// `brain.run.respond`: hands the answer to the paused run, which sends it with
    /// `POST /v1/workflows/respond` and carries on. Returns once the Brain accepted it.
    pub async fn run_respond(&self, mut p: RunRespondParams) -> BrainResult<Value> {
        self.require_enabled()?;
        if !is_wire_id(&p.run_id) || !is_wire_id(&p.wait_id) || !is_wire_id(&p.choice) {
            return Err(BrainClientError::Invalid(
                "run_id, wait_id and choice must be ids (1-128 of A-Z a-z 0-9 - _ . :)".into(),
            ));
        }
        let answer = p
            .answer
            .take()
            .map(zeroize::Zeroizing::new)
            .filter(|a| !a.trim().is_empty());
        if answer
            .as_ref()
            .is_some_and(|a| a.chars().count() > limits::MAX_ANSWER_CHARS)
        {
            return Err(BrainClientError::Invalid(format!(
                "the answer must be at most {} characters",
                limits::MAX_ANSWER_CHARS
            )));
        }
        let answered_by = p.answered_by;
        self.waits
            .answer(
                &p.run_id,
                HumanAnswer {
                    wait_id: p.wait_id.clone(),
                    choice: p.choice.clone(),
                    answer,
                    answered_by,
                },
            )
            .await?;
        Ok(json!({
            "run_id": p.run_id,
            "wait_id": p.wait_id,
            "choice": p.choice,
            "answered_by": answered_by,
            "responded": true,
        }))
    }

    /// `brain.run.events`: the run's events from the Brain (`POST /v1/workflows/events`).
    /// Only id- and code-shaped values are passed on. `history_incomplete`: the cell lost the
    /// run's older events (engine 20), so a page without an ending is no proof there was none.
    pub async fn run_events(&self, p: RunEventsParams) -> BrainResult<Value> {
        // Readiness first (no store read when Tamma AI is off), then the engine that sealed
        // this run must know the device.
        self.check_ready(|s| s.registered_on(Engine::Full) || s.registered_on(Engine::Lite))?;
        let r = self
            .store
            .run(&p.run_id)?
            .ok_or_else(|| BrainClientError::NotFound(format!("brain run `{}`", p.run_id)))?;
        let run_token = r.run_token.ok_or_else(|| {
            BrainClientError::NotFound(format!("brain run `{}` has no events", p.run_id))
        })?;
        self.check_can_continue(Some(&run_token))?;
        let resp = self
            .client()?
            .run_events(&RunEventsRequest {
                run_token,
                after_seq: p.after_seq.unwrap_or(0),
            })
            .await?;
        let events: Vec<RunEvent> = resp
            .events
            .into_iter()
            .take(limits::MAX_RUN_EVENTS)
            .filter_map(ids_only_event)
            .collect();
        Ok(json!({
            "run_id": r.run_id,
            "count": events.len(),
            "events": events,
            "history_incomplete": resp.history_incomplete,
        }))
    }

    /// `brain.run.cancel`. A child run is driven by its root's task, so cancelling a child
    /// cancels the whole run from its root (which also closes any question it waits on).
    pub fn run_cancel(&self, p: RunIdParams) -> BrainResult<Value> {
        let r = self
            .store
            .run(&p.run_id)?
            .ok_or_else(|| BrainClientError::NotFound(format!("brain run `{}`", p.run_id)))?;
        let mut root = r.clone();
        for _ in 0..=limits::MAX_WORKFLOW_DEPTH {
            let Some(parent) = root.parent_run_id.clone() else {
                break;
            };
            match self.store.run(&parent)? {
                Some(pr) => root = pr,
                None => break,
            }
        }
        let token = self
            .active
            .lock()
            .ok()
            .and_then(|a| a.get(&root.run_id).cloned());
        // A finished child never cancels the root it belonged to.
        let token = token.filter(|_| root.run_id == r.run_id || !status::is_terminal(&r.status));
        // A run Tamma's stop left `interrupted` is still live on the cell: cancelling it ends it
        // there too, and it is never picked up again.
        let live = !status::is_terminal(&r.status) || r.status == status::INTERRUPTED;
        let cancelled = match token {
            Some(t) => {
                // Kept before the run sees it, so a stop at the same time cannot turn the
                // person's cancel into a pause.
                if root.depth == 0 {
                    self.store.mark_cancel_pending(&root.run_id)?;
                }
                t.cancel();
                true
            }
            None if live => {
                if r.depth == 0 {
                    self.store.mark_cancel_pending(&r.run_id)?;
                    self.spawn_pending_cancels();
                } else {
                    self.store.update_run(
                        &r.run_id,
                        &RunUpdate {
                            status: Some(status::CANCELLED),
                            ..Default::default()
                        },
                    )?;
                }
                true
            }
            None => false,
        };
        let mut v = json!({"run_id": r.run_id, "cancelled": cancelled});
        if root.run_id != r.run_id {
            v["root_run_id"] = json!(root.run_id);
        }
        Ok(v)
    }

    /// Sends the cell every person's cancel it has not confirmed (one Tamma stopped before
    /// sending, or one the cell could not take then). Each stays to send until the cell
    /// answers; a cell that refuses one for good (the run is gone) ends it too.
    pub async fn send_pending_cancels(&self) {
        let Ok(ids) = self.store.pending_cancels() else {
            return;
        };
        if ids.is_empty() {
            return;
        }
        let Ok(client) = self.client() else {
            return;
        };
        for id in ids {
            send_pending_cancel(&self.store, &client, &id).await;
        }
    }

    /// [`Self::send_pending_cancels`] in the background, when there is a runtime to run it on
    /// (otherwise the next start sends it).
    fn spawn_pending_cancels(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let (Ok(client), store) = (self.client(), self.store.clone()) else {
            return;
        };
        self.tasks.spawn(async move {
            if let Ok(ids) = store.pending_cancels() {
                for id in ids {
                    send_pending_cancel(&store, &client, &id).await;
                }
            }
        });
    }

    /// Checks whether a Brain cell run still exists or has been purged/expired by the cell.
    ///
    /// Returns [`CellRunPresence::Missing`] only when the cell explicitly reports `not_found`
    /// (`ErrorCode::NotFound`) or the run already recorded cell expiry. Gateway token expiry
    /// (`run_token_expired` / `BRAIN.RUN_TOKEN_EXPIRED`), connectivity errors, offline mode, and
    /// transient outages return [`CellRunPresence::Unknown`] so callers never strip local markers
    /// while the cell may still hold the run (e.g. waiting at `ambiguity.ask`).
    pub async fn cell_run_presence(&self, run_id: &str) -> BrainResult<CellRunPresence> {
        if self
            .active
            .lock()
            .map(|a| a.contains_key(run_id))
            .unwrap_or(false)
        {
            return Ok(CellRunPresence::Exists);
        }
        let Some(record) = self.store.run(run_id)? else {
            return Ok(CellRunPresence::Unknown);
        };
        if matches!(
            record.escalation_code.as_deref(),
            Some("run_expired" | "wait_expired")
        ) || record.last_error_code.as_deref() == Some("BRAIN.NOT_FOUND")
        {
            return Ok(CellRunPresence::Missing);
        }
        if record.status == status::COMPLETED {
            return Ok(CellRunPresence::Exists);
        }
        let Some(run_token) = record.run_token else {
            return Ok(CellRunPresence::Unknown);
        };
        if self.check_can_continue(Some(&run_token)).is_err() {
            return Ok(CellRunPresence::Unknown);
        }
        let client = match self.client() {
            Ok(c) => c,
            Err(_) => return Ok(CellRunPresence::Unknown),
        };
        // `EvaluateAsync` requires a receipt for every kind except `Ambiguity` before calling
        // `LoadOwnedAsync`; probing with `Ambiguity` and no issue/receipt reaches the cell lookup.
        let probe = EvaluateRequest {
            run_token,
            kind: EvaluateKind::Ambiguity,
            autonomy: AutonomyLevel::Supervised,
            issue: None,
            receipt: None,
        };
        match client.evaluate(&probe).await {
            Ok(_) => Ok(CellRunPresence::Exists),
            Err(e) if e.is_run_missing() => {
                let code = e.stable_code();
                let _ = self.store.update_run(
                    run_id,
                    &RunUpdate {
                        status: Some(status::HALTED),
                        escalation: Some(("run_expired", "The cell run is no longer present.")),
                        last_error_code: Some(&code),
                        ..Default::default()
                    },
                );
                Ok(CellRunPresence::Missing)
            }
            Err(e) if matches!(e.code(), Some(ErrorCode::Conflict | ErrorCode::StaleStep)) => {
                Ok(CellRunPresence::Exists)
            }
            Err(_) => Ok(CellRunPresence::Unknown),
        }
    }
}

/// What [`BrainService::resume_run`] did with a run a restart left `interrupted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeOutcome {
    /// A driver goes on with it from where the cell says it is.
    Resumed,
    /// It is already being driven: nothing else was started.
    AlreadyDriven,
    /// It cannot go on here; it stays `interrupted`.
    NotResumable,
    /// Tamma is stopping: the restart picks it up.
    Stopping,
    /// This computer could not ask right now (signed out, a refused seat, what the run had
    /// reached could not be read): it stays `interrupted` and is tried again later, never
    /// started afresh.
    Retry,
    /// The cell could not answer right now (it could not be reached, was busy, or failed on
    /// its side): as [`ResumeOutcome::Retry`], and the caller bounds how often in a row.
    CellUnavailable,
    /// The try failed on this computer (its local state, its input, its Brain URL): tried
    /// again and counted with [`ResumeOutcome::CellUnavailable`], so it too ends at the
    /// caller's bound.
    FailedHere,
    /// The person is asked, for this reason: nothing tells where the run stopped
    /// ([`HISTORY_INCOMPLETE`]), the cell refused the resume for good ([`RESUME_REFUSED`]),
    /// it finished in a way this computer cannot end it with ([`ENDED_ON_CELL`]), or what the
    /// run had reached here cannot be used (the executor's code). It is neither redone nor
    /// skipped.
    Escalated(&'static str),
    /// The cell had finished it while Tamma was stopped (engine 21 answers a resume with the
    /// ending: completed, not delivered or escalated): it ends here the same way, and nothing
    /// says it went on.
    Finished,
    /// The cell had ended it while Tamma was stopped (its question or its time ran out): it
    /// ends here the same way.
    Ended(HaltCode),
}

/// What [`BrainService::resume_decision`] found.
enum Pick {
    /// Go on: the client that asked, the token, the decision, and whether the decision was
    /// rebuilt from the open list.
    Go {
        client: Box<RemoteWorkflowBrain>,
        token: String,
        decision: Box<Decision>,
        listed: bool,
    },
    Not,
    /// This computer cannot ask now.
    Later,
    /// The cell could not answer now.
    CellLater,
    /// The try failed on this computer.
    FailedHere,
    /// Its kept `for_each` lists cannot be read: the run cannot go on.
    Unreadable,
    /// The person is asked, for this reason ([`HISTORY_INCOMPLETE`], [`RESUME_REFUSED`],
    /// [`ENDED_ON_CELL`]).
    Escalate(&'static str),
}

/// What `respond {resume_state}` said of a run ([`BrainService::resume_at_step`]).
enum AtStep {
    /// Where the run is, or a try that failed ([`failed_try`]).
    Picked(Pick),
    /// The cell has no run to resume here, for good: it waits on a person (a Full cell), the
    /// token moved on or expired, or the run is unknown to it.
    Refused,
    /// The cell says the run finished (`409 instance_finished`): only its events say how.
    Finished,
}

/// A try to resume that failed with `e`: [`Pick::Later`] when only this computer can put it
/// right ([`BrainClientError::this_computer_can_fix`], never counted), [`Pick::CellLater`]
/// when the cell could not answer now, and [`Pick::FailedHere`] when the try failed on this
/// computer ([`BrainClientError::failed_here`]): both tried again and counted, so they end at
/// the engine's bound. Otherwise it is the cell's own answer, which asking again would only
/// repeat: the person is asked ([`RESUME_REFUSED`]).
fn failed_try(e: &BrainClientError) -> Pick {
    if e.this_computer_can_fix() {
        Pick::Later
    } else if e.failed_here() {
        Pick::FailedHere
    } else if e.cell_may_answer_later() {
        Pick::CellLater
    } else {
        Pick::Escalate(RESUME_REFUSED)
    }
}

/// How a run the cell refused to go on with stands there, from its events.
enum OnCell {
    /// It ended for this reason (an expired wait or run): it ends here the same way.
    Ended(HaltReason),
    /// Its whole history says no such ending: a fresh run continues the work.
    NotEnded,
    /// It finished in a way this computer cannot end it with (completed, not delivered,
    /// escalated, or an outcome it does not know): the person is asked ([`ENDED_ON_CELL`]).
    EndedOtherwise,
    /// Its history is incomplete and shows no ending: nothing tells whether finished steps
    /// would be repeated or skipped.
    CannotTell,
}

/// Sends the cell the pending cancel of `run_id` with the run's newest token (a cancel is
/// idempotent on the cell: an ended run answers with how it ended).
async fn send_pending_cancel(store: &BrainStore, client: &RemoteWorkflowBrain, run_id: &str) {
    let Ok(Some(r)) = store.run(run_id) else {
        return;
    };
    if !r.cancel_pending {
        return;
    }
    let Some(run_token) = r.run_token else {
        let _ = store.cancel_sent(run_id);
        return;
    };
    let sent = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        client.cancel_run(&crate::protocol::CancelRunRequest { run_token }),
    )
    .await;
    match sent {
        Ok(Ok(_)) => {
            let _ = store.cancel_sent(run_id);
        }
        Ok(Err(e)) if !e.is_transient() && !e.is_unauthorized() => {
            tracing::info!(run_id, error_code = %e.stable_code(), "the cell refused a cancel");
            let _ = store.cancel_sent(run_id);
        }
        _ => tracing::info!(run_id, "a cancel waits to be sent to the cell"),
    }
}

/// The question a run waits on, as the cell lists it (`/workflows/active`), to show again.
/// The list carries no step sequence (kept here) and none of the wait's local-fill or binding
/// fields: a wait that needs them cannot be told apart, so it is shown as listed.
fn resumed_wait(w: ActiveWait, step_seq: u32) -> AwaitHumanDirective {
    AwaitHumanDirective {
        wait_id: w.wait_id,
        step_seq,
        stage_id: w.stage_id,
        kind: w.kind,
        reason_code: w.reason_code,
        question: w.question,
        options: w.options,
        action_key: w.action_key,
        assumed: w.assumed,
        assumption_reason: w.assumption_reason,
        // The cell's own timer closes the wait (`0`: no deadline here).
        expires_at_ms: w.expires_at_ms.unwrap_or(0),
        questions: w.questions,
        binds: None,
        question_fill: None,
        questions_from: None,
        reads_stages: Vec::new(),
        answer_stays_local: None,
    }
}

/// Keeps an event only if its kind is id-shaped, and drops any other value that is not.
fn ids_only_event(mut e: RunEvent) -> Option<RunEvent> {
    if !is_wire_id(&e.kind) {
        return None;
    }
    for v in [
        &mut e.stage_id,
        &mut e.from_stage,
        &mut e.to_stage,
        &mut e.action_key,
        &mut e.action_outcome,
        &mut e.wait_id,
        &mut e.choice,
        &mut e.outcome,
        &mut e.reason_code,
    ] {
        if v.as_deref().is_some_and(|s| !is_wire_id(s)) {
            *v = None;
        }
    }
    Some(e)
}

fn valid_label(label: Option<String>) -> BrainResult<Option<String>> {
    match label {
        Some(l) => {
            let l = l.trim().to_owned();
            if l.is_empty() || l.chars().count() > 64 || l.chars().any(char::is_control) {
                return Err(BrainClientError::Invalid(
                    "label must be 1-64 printable characters".into(),
                ));
            }
            Ok(Some(l))
        }
        None => Ok(None),
    }
}

fn to_json<T: serde::Serialize>(v: &T) -> BrainResult<Value> {
    serde_json::to_value(v).map_err(|e| BrainClientError::Local(e.to_string()))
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

#[cfg(test)]
#[path = "../tests/unit/service_fallbacks.rs"]
mod fallback_tests;
