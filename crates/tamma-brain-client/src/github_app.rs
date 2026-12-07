//! The "Tamma Desktop" GitHub App on this computer: connect (install + ticket confirmation),
//! repo bindings and the background event long-poll.
//!
//! Privacy: the gateway only ever receives numbers (installation and repository ids, the event
//! cursor) and the one-time install ticket. Which project a repository belongs to stays in
//! `brain.sqlite` on this computer. Events carry ids and event types only; the host reads any
//! content from GitHub itself with the user's own GitHub sign-in.
//!
//! * **Connect**: a loopback listener on `127.0.0.1:<port>` receives the ticket after the
//!   browser install (`GET /github/linked?ticket=…`); without a listener the user types the
//!   code from the page. Either way the ticket is confirmed with
//!   `POST /v2/github/installations`.
//! * **Bindings**: every registered project whose `origin` is on GitHub is bound at start-up,
//!   once a day (bindings lapse after 30 days) and whenever projects are added or removed.
//! * **Events**: `GET /v2/events` long-polls with the persisted cursor (acknowledging what was
//!   handled), backs off on errors and falls back to plain polling when held requests keep
//!   timing out. At start-up and on a gap the host reconciles from GitHub directly.
//!
//! Nothing here logs an event, a ticket or a token: failures are logged by stable code only.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use tamma_core::descriptors::{self, Budget, Permit};
use tamma_core::loopback_requests::RefusalLog;
use tracing::instrument::WithSubscriber as _;

use crate::device::now_ms;
use crate::error::{BrainClientError, BrainResult, ENTITLEMENT_REQUIRED};
use crate::github::{normalize_ticket, parse_cursor, EventsResponse, GitHubEvent, LOOPBACK_PATH};
use crate::service::BrainService;
use crate::store::BrainStore;

/// A registered project whose `origin` remote is a GitHub repository. Local only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalRepo {
    pub project_id: String,
    pub project_name: String,
    /// `owner/name`.
    pub repo: String,
}

/// What the GitHub App needs from the rest of Tamma (implemented by the background service).
/// Every method runs on a blocking thread.
pub trait GithubHost: Send + Sync + std::fmt::Debug {
    /// Registered projects whose `origin` is on GitHub.
    fn github_projects(&self) -> Vec<LocalRepo>;
    /// The repository's numeric id, read with the user's own GitHub sign-in. `Err` carries a
    /// plain-English reason.
    fn repo_id(&self, project_id: &str, repo: &str) -> Result<u64, String>;
    /// Events for projects, ids and event types only. The host reads content from GitHub.
    fn deliver(&self, batch: &[(String, GitHubEvent)]);
    /// Re-read these projects' issues from GitHub (start-up, or events were dropped).
    fn reconcile(&self, project_ids: &[String]);
}

/// Timing knobs (tests shrink them).
#[derive(Debug, Clone)]
pub struct GithubAppConfig {
    /// How long one `GET /v2/events` is held (seconds, at most 55).
    pub long_wait_s: u64,
    /// Plain-polling interval once long-polls keep timing out.
    pub plain_interval: Duration,
    /// Long-poll timeouts in a row before falling back to plain polling.
    pub timeouts_before_plain: u32,
    /// How long plain polling lasts before long-polling is tried again.
    pub plain_for: Duration,
    pub backoff_base: Duration,
    pub backoff_max: Duration,
    /// Bindings are re-posted this often (they lapse after 30 days).
    pub sync_every: Duration,
    /// How soon a sync that could not reach the gateway is retried.
    pub sync_retry: Duration,
    /// How often an idle or paused loop looks again.
    pub idle_check: Duration,
    /// Longest wait for the browser install.
    pub connect_timeout: Duration,
}

impl Default for GithubAppConfig {
    fn default() -> Self {
        GithubAppConfig {
            long_wait_s: 50,
            plain_interval: Duration::from_secs(60),
            timeouts_before_plain: 3,
            plain_for: Duration::from_secs(30 * 60),
            backoff_base: Duration::from_secs(2),
            backoff_max: Duration::from_secs(5 * 60),
            sync_every: Duration::from_secs(24 * 3600),
            sync_retry: Duration::from_secs(5 * 60),
            idle_check: Duration::from_secs(60),
            connect_timeout: Duration::from_secs(10 * 60),
        }
    }
}

/// Where a connect attempt is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectStatus {
    Waiting,
    Confirming,
    Connected,
    Cancelled,
    Expired,
    Failed,
}

impl ConnectStatus {
    /// Connected, cancelled, expired or failed: the attempt is over.
    pub fn is_final(self) -> bool {
        !matches!(self, ConnectStatus::Waiting | ConnectStatus::Confirming)
    }
}

/// Whether a refused confirmation was about the code itself (mistyped, used, or another
/// account's): the attempt keeps waiting for the right one.
fn code_refused(message: &str) -> bool {
    [copy::CODE_SHAPE, copy::CODE_USED, copy::CODE_OTHER].contains(&message)
}

/// A connect attempt as the app sees it (never the ticket).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectView {
    pub connect_id: String,
    pub status: ConnectStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    /// No loopback listener: the user types the code GitHub's page shows.
    pub needs_code: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug)]
struct ConnectEntry {
    view: ConnectView,
    cancel: CancellationToken,
}

/// How events are arriving right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Off,
    Live,
    Interval,
    Retrying,
    Paused,
}

#[derive(Debug, Clone)]
struct Live {
    mode: Mode,
    problem: Option<String>,
}

// ── local state ─────────────────────────────────────────────────────────────────────────────

/// One seat's GitHub App state (`github_seat` row).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GhState {
    pub installation_id: Option<u64>,
    pub connected_at_ms: Option<u64>,
    pub cursor: String,
    pub last_event_at_ms: Option<u64>,
    pub last_sync_at_ms: Option<u64>,
    pub problem: Option<String>,
}

/// `github_seat_bindings` row: one project's repository and whether it is bound.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GhBinding {
    pub project_id: String,
    pub project_name: String,
    pub repo: String,
    pub repo_id: Option<u64>,
    pub installation_id: Option<u64>,
    pub bound_at_ms: Option<u64>,
    pub problem: Option<String>,
}

fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn opt_u64(v: Option<i64>) -> Option<u64> {
    v.and_then(|n| u64::try_from(n).ok())
}

/// The key a seat's GitHub App state is stored under: a hash of the gateway origin and the
/// seat's tenant and seat ids (the gateway keys its own GitHub state by `(tid, sub)`). `None`
/// when the seat value doesn't name both: such a seat gets no GitHub state at all.
pub fn seat_key(origin: &str, seat: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    let (tid, sub) = crate::device::unverified_seat_identity(seat)?;
    let mut h = Sha256::new();
    for part in ["tamma-gh-seat", origin, &tid, &sub] {
        h.update(part.as_bytes());
        h.update([0]);
    }
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Whether `seat` (at `origin`) is another seat than the stored session `prev`, as far as
/// GitHub App state goes: their seat keys differ. A different gateway, tenant or seat id, or a
/// key on only one side (asymmetric claims), is a change; two seats that can't have GitHub
/// state at all (no key on either side) are not.
pub(crate) fn seat_changed(
    prev: Option<&crate::device::SeatSession>,
    origin: &str,
    seat: &str,
) -> bool {
    let before = prev.and_then(|p| seat_key(&p.brain_origin, &p.seat_jwt));
    before != seat_key(origin, seat)
}

impl BrainStore {
    /// The current GitHub App epoch (see [`Self::gh_reset`]).
    pub fn gh_epoch(&self) -> u64 {
        self.gh_epoch.load(Ordering::SeqCst)
    }

    /// Writes for `seat`, applied only while `epoch` is current.
    pub fn gh_at(&self, epoch: u64, seat: &str) -> GhWriter<'_> {
        GhWriter {
            store: self,
            epoch: Some(epoch),
            seat: seat.to_owned(),
        }
    }

    /// Writes for `seat` whatever the epoch (tests and local maintenance only).
    pub fn gh_unchecked(&self, seat: &str) -> GhWriter<'_> {
        GhWriter {
            store: self,
            epoch: None,
            seat: seat.to_owned(),
        }
    }

    /// Runs after every reset (the GitHub App cancels its requests and connect attempt).
    pub fn gh_on_reset(&self, hook: crate::store::GhResetHook) {
        if let Ok(mut h) = self.gh_hooks.lock() {
            h.push(hook);
        }
    }

    /// Forgets the GitHub App state of every seat on this computer and moves the epoch on, so
    /// nothing still in flight can write anything back. Called before a sign-in as another
    /// seat, on sign-out, URL changes, revocation, Tamma AI off and Disconnect.
    pub fn gh_reset(&self) -> BrainResult<()> {
        {
            let c = self.lock()?;
            self.gh_epoch.fetch_add(1, Ordering::SeqCst);
            c.execute("DELETE FROM github_seat_bindings", [])?;
            c.execute("DELETE FROM github_seat", [])?;
        }
        let hooks: Vec<crate::store::GhResetHook> =
            self.gh_hooks.lock().map(|h| h.clone()).unwrap_or_default();
        for hook in hooks {
            hook();
        }
        Ok(())
    }

    /// `seat`'s state (defaults when it has none).
    pub fn gh_state(&self, seat: &str) -> BrainResult<GhState> {
        let c = self.lock()?;
        let st = c
            .query_row(
                "SELECT installation_id, connected_at_ms, cursor, last_event_at_ms, last_sync_at_ms, problem
                 FROM github_seat WHERE seat_key = ?1",
                [seat],
                |r| {
                    Ok(GhState {
                        installation_id: opt_u64(r.get(0)?),
                        connected_at_ms: opt_u64(r.get(1)?),
                        cursor: r.get(2)?,
                        last_event_at_ms: opt_u64(r.get(3)?),
                        last_sync_at_ms: opt_u64(r.get(4)?),
                        problem: r.get(5)?,
                    })
                },
            )
            .optional()?;
        Ok(st.unwrap_or_else(|| GhState {
            cursor: "0".into(),
            ..GhState::default()
        }))
    }

    /// `seat`'s bindings.
    pub fn gh_bindings(&self, seat: &str) -> BrainResult<Vec<GhBinding>> {
        let c = self.lock()?;
        let mut stmt = c.prepare(
            "SELECT project_id, project_name, repo, repo_id, installation_id, bound_at_ms, problem
             FROM github_seat_bindings WHERE seat_key = ?1 ORDER BY project_name, project_id",
        )?;
        let rows = stmt
            .query_map([seat], |r| {
                Ok(GhBinding {
                    project_id: r.get(0)?,
                    project_name: r.get(1)?,
                    repo: r.get(2)?,
                    repo_id: opt_u64(r.get(3)?),
                    installation_id: opt_u64(r.get(4)?),
                    bound_at_ms: opt_u64(r.get(5)?),
                    problem: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Whether any GitHub App state exists on this computer, for any seat.
    pub fn gh_any_state(&self) -> BrainResult<bool> {
        let c = self.lock()?;
        let n: i64 = c.query_row(
            "SELECT (SELECT COUNT(*) FROM github_seat) + (SELECT COUNT(*) FROM github_seat_bindings)",
            [],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }
}

/// Writes to one seat's GitHub App state. With an epoch, each write is applied only while that
/// epoch is still current (checked under the connection lock), so nothing that started before
/// a reset can bring old state back; and a write only ever touches its own seat's rows.
/// Returns whether the write was applied.
#[derive(Debug, Clone)]
pub struct GhWriter<'a> {
    store: &'a BrainStore,
    epoch: Option<u64>,
    seat: String,
}

impl GhWriter<'_> {
    fn exec(
        &self,
        f: impl FnOnce(&rusqlite::Connection, &str) -> rusqlite::Result<()>,
    ) -> BrainResult<bool> {
        let c = self.store.lock()?;
        if self.epoch.is_some_and(|e| e != self.store.gh_epoch()) {
            return Ok(false);
        }
        c.execute(
            "INSERT OR IGNORE INTO github_seat (seat_key) VALUES (?1)",
            [&self.seat],
        )?;
        f(&c, &self.seat)?;
        Ok(true)
    }

    pub fn set_installation(&self, installation_id: Option<u64>, at_ms: u64) -> BrainResult<bool> {
        self.exec(|c, seat| {
            c.execute(
                "UPDATE github_seat SET installation_id = ?2,
                    connected_at_ms = CASE WHEN ?2 IS NULL THEN NULL ELSE ?3 END WHERE seat_key = ?1",
                params![seat, installation_id.map(to_i64), to_i64(at_ms)],
            )
            .map(|_| ())
        })
    }

    /// Stores the cursor only if it moves forward (cursors compare as integers).
    pub fn set_cursor(&self, cursor: &str) -> BrainResult<bool> {
        let Some(next) = parse_cursor(cursor) else {
            return Ok(false);
        };
        self.exec(|c, seat| {
            let current: String = c.query_row(
                "SELECT cursor FROM github_seat WHERE seat_key = ?1",
                [seat],
                |r| r.get(0),
            )?;
            if next >= parse_cursor(&current).unwrap_or(0) {
                c.execute(
                    "UPDATE github_seat SET cursor = ?2 WHERE seat_key = ?1",
                    params![seat, next.to_string()],
                )?;
            }
            Ok(())
        })
    }

    pub fn set_last_event(&self, at_ms: u64) -> BrainResult<bool> {
        self.exec(|c, seat| {
            c.execute(
                "UPDATE github_seat SET last_event_at_ms = ?2 WHERE seat_key = ?1",
                params![seat, to_i64(at_ms)],
            )
            .map(|_| ())
        })
    }

    pub fn set_last_sync(&self, at_ms: u64) -> BrainResult<bool> {
        self.exec(|c, seat| {
            c.execute(
                "UPDATE github_seat SET last_sync_at_ms = ?2 WHERE seat_key = ?1",
                params![seat, to_i64(at_ms)],
            )
            .map(|_| ())
        })
    }

    pub fn set_problem(&self, problem: Option<&str>) -> BrainResult<bool> {
        self.exec(|c, seat| {
            c.execute(
                "UPDATE github_seat SET problem = ?2 WHERE seat_key = ?1",
                params![seat, problem],
            )
            .map(|_| ())
        })
    }

    pub fn put_binding(&self, b: &GhBinding) -> BrainResult<bool> {
        self.exec(|c, seat| {
            c.execute(
                "INSERT INTO github_seat_bindings
                    (seat_key, project_id, project_name, repo, repo_id, installation_id, bound_at_ms, problem)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(seat_key, project_id) DO UPDATE SET project_name = ?3, repo = ?4,
                    repo_id = ?5, installation_id = ?6, bound_at_ms = ?7, problem = ?8",
                params![
                    seat,
                    b.project_id,
                    b.project_name,
                    b.repo,
                    b.repo_id.map(to_i64),
                    b.installation_id.map(to_i64),
                    b.bound_at_ms.map(to_i64),
                    b.problem
                ],
            )
            .map(|_| ())
        })
    }

    pub fn delete_binding(&self, project_id: &str) -> BrainResult<bool> {
        self.exec(|c, seat| {
            c.execute(
                "DELETE FROM github_seat_bindings WHERE seat_key = ?1 AND project_id = ?2",
                params![seat, project_id],
            )
            .map(|_| ())
        })
    }
}

// ── plain-English messages ──────────────────────────────────────────────────────────────────

mod copy {
    pub const TURN_ON: &str =
        "Turn on Tamma AI first. GitHub updates come through your Tamma AI seat.";
    pub const SIGN_IN: &str = "Sign in to Tamma AI first.";
    pub const SIGN_IN_AGAIN: &str =
        "Tamma AI couldn't confirm your sign-in. Sign in again in Settings → Tamma AI.";
    pub const SET_UP: &str = "Finish setting up Tamma AI on this computer first.";
    pub const NOTICE: &str = "Review and accept the Tamma AI data notice first.";
    pub const SEAT: &str = "GitHub updates need a Tamma AI seat with Tamma AI included.";
    pub const OFFLINE: &str = "Can't reach Tamma AI right now. Tamma will keep trying.";
    pub const UNAVAILABLE: &str =
        "GitHub updates are unavailable for a moment. Tamma will keep trying.";
    pub const CODE_SHAPE: &str =
        "That code doesn't look right. It has ten letters and numbers, like ABCDE-12345.";
    pub const CODE_USED: &str =
        "That code has expired or was already used. Click Connect to start again.";
    pub const CODE_OTHER: &str =
        "That code was started from a different Tamma account. Click Connect on this computer to start again.";
    pub const EXPIRED: &str =
        "The GitHub page wasn't finished in time. Click Connect to try again.";
    pub const CANCELLED: &str = "Connecting was cancelled.";
    pub const NOT_INSTALLED: &str = "Tamma Desktop isn't installed for this repository's owner on GitHub. Click Connect and choose this repository.";
    pub const NOT_IN_APP: &str = "This repository isn't in the Tamma Desktop app on GitHub, or the GitHub account that connected it can't see it. Add it to the app on GitHub, then click Check again.";
    pub const UNINSTALLED: &str =
        "The Tamma Desktop app was uninstalled on GitHub. Click Connect to get updates again.";
    pub const SUSPENDED: &str =
        "The Tamma Desktop app is suspended on GitHub. Unsuspend it there to get updates again.";
    pub const REMOVED: &str = "This repository was removed from the Tamma Desktop app on GitHub. Add it back there, then click Check again.";
    pub const FAILED: &str = "Something went wrong. Try again in a moment.";
}

/// A plain-English reason for a failed gateway call (never the server's own text).
fn plain(e: &BrainClientError) -> &'static str {
    match e {
        BrainClientError::TammaAiDisabled => copy::TURN_ON,
        BrainClientError::NotSignedIn => copy::SIGN_IN,
        BrainClientError::DeviceNotRegistered => copy::SET_UP,
        BrainClientError::ConsentRequired => copy::NOTICE,
        BrainClientError::Transport(_) => copy::OFFLINE,
        _ if e.stable_code() == ENTITLEMENT_REQUIRED => copy::SEAT,
        _ => match e.http_status() {
            Some(401) => copy::SIGN_IN_AGAIN,
            Some(429) | Some(502..=504) => copy::UNAVAILABLE,
            _ => copy::FAILED,
        },
    }
}

fn confirmation_client<T>(
    ready: BrainResult<()>,
    client: impl FnOnce() -> BrainResult<T>,
) -> Result<T, &'static str> {
    ready.and_then(|()| client()).map_err(|e| plain(&e))
}

fn interval_active(until: Option<tokio::time::Instant>, now: tokio::time::Instant) -> bool {
    until.is_some_and(|deadline| now < deadline)
}

fn confirm_message(e: &BrainClientError) -> &'static str {
    match (e, e.http_status()) {
        (BrainClientError::Invalid(_), _) | (_, Some(400)) => copy::CODE_SHAPE,
        (_, Some(404)) | (_, Some(410)) => copy::CODE_USED,
        (_, Some(403)) if e.stable_code() != ENTITLEMENT_REQUIRED => copy::CODE_OTHER,
        _ => plain(e),
    }
}

// ── the service ─────────────────────────────────────────────────────────────────────────────

/// What one piece of work (a pass of the event loop, a sync, a connect attempt) started under:
/// the reset epoch, the seat it works for, and the generation token a reset cancels. After
/// every await the work checks it is still current before doing anything else.
#[derive(Debug, Clone)]
pub struct Attempt {
    epoch: u64,
    seat: String,
    cancel: CancellationToken,
}

/// Why work stopped: a reset, another seat, or shutdown.
fn stale() -> BrainClientError {
    BrainClientError::Cancelled
}

/// The GitHub App connection for this computer.
pub struct GithubApp {
    brain: Arc<BrainService>,
    host: Arc<dyn GithubHost>,
    cfg: GithubAppConfig,
    wake: Notify,
    connect: Mutex<Option<ConnectEntry>>,
    live: Mutex<Live>,
    /// Cancelled and replaced by every reset; each [`Attempt`] holds the one it started with.
    gen: Mutex<CancellationToken>,
    projects_dirty: AtomicBool,
    reconcile_due: AtomicBool,
    shutdown: CancellationToken,
    tasks: tokio_util::task::TaskTracker,
    sync_lock: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for GithubApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubApp").finish_non_exhaustive()
    }
}

impl GithubApp {
    pub fn new(
        brain: Arc<BrainService>,
        host: Arc<dyn GithubHost>,
        cfg: GithubAppConfig,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak: &std::sync::Weak<GithubApp>| {
            let weak = weak.clone();
            brain.store().gh_on_reset(Arc::new(move || {
                if let Some(app) = weak.upgrade() {
                    app.after_reset();
                }
            }));
            let shutdown = CancellationToken::new();
            GithubApp {
                brain,
                host,
                cfg,
                wake: Notify::new(),
                connect: Mutex::new(None),
                live: Mutex::new(Live {
                    mode: Mode::Off,
                    problem: None,
                }),
                gen: Mutex::new(shutdown.child_token()),
                projects_dirty: AtomicBool::new(true),
                reconcile_due: AtomicBool::new(true),
                shutdown,
                tasks: tokio_util::task::TaskTracker::new(),
                sync_lock: tokio::sync::Mutex::new(()),
            }
        })
    }

    /// Forgets the GitHub App state for this computer (see [`BrainStore::gh_reset`]); the
    /// held request, any sync and any connect attempt stop at their next step.
    pub fn reset(&self) -> BrainResult<()> {
        self.store().gh_reset()
    }

    /// Runs after any reset, wherever it came from: cancels the generation every attempt
    /// holds, and a pending connect attempt.
    fn after_reset(&self) {
        if let Ok(mut g) = self.gen.lock() {
            g.cancel();
            *g = self.shutdown.child_token();
        }
        if let Ok(mut g) = self.connect.lock() {
            if let Some(e) = g.take() {
                e.cancel.cancel();
            }
        }
        self.set_live(Mode::Off, None);
        self.reconcile_due.store(true, Ordering::SeqCst);
        self.projects_dirty.store(true, Ordering::SeqCst);
        self.wake.notify_one();
    }

    fn store(&self) -> &Arc<BrainStore> {
        self.brain.store()
    }

    /// The current seat's attempt context, or `None` when no seat can have GitHub state.
    pub fn attempt(&self) -> Option<Attempt> {
        let epoch = self.store().gh_epoch();
        let cancel = self.gen.lock().ok()?.clone();
        let seat = self.brain.github_seat_key()?;
        Some(Attempt {
            epoch,
            seat,
            cancel,
        })
    }

    /// Whether `a` is still current: no reset, no other seat, not cancelled, not shutting down.
    fn still(&self, a: &Attempt) -> bool {
        !self.shutdown.is_cancelled()
            && !a.cancel.is_cancelled()
            && self.store().gh_epoch() == a.epoch
            && self.brain.github_seat_key().as_deref() == Some(a.seat.as_str())
    }

    fn check(&self, a: &Attempt) -> BrainResult<()> {
        if self.still(a) {
            Ok(())
        } else {
            Err(stale())
        }
    }

    fn writer(&self, a: &Attempt) -> GhWriter<'_> {
        self.store().gh_at(a.epoch, &a.seat)
    }

    /// A gateway client that sends only as the attempt's seat: another bearer (a refresh into
    /// another seat, a new sign-in) fails the request before it goes out.
    fn client_for(&self, a: &Attempt) -> BrainResult<crate::client::RemoteWorkflowBrain> {
        Ok(self.brain.client()?.pinned_to(a.seat.clone()))
    }

    /// Runs `fut` unless the attempt is cancelled first (a reset): cancellation always wins.
    async fn guarded<T>(
        &self,
        a: &Attempt,
        fut: impl std::future::Future<Output = BrainResult<T>>,
    ) -> BrainResult<T> {
        tokio::select! {
            biased;
            _ = a.cancel.cancelled() => Err(stale()),
            r = fut => r,
        }
    }

    /// Starts the background loop (bindings and events). Call once, inside a Tokio runtime.
    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        self.tasks.spawn(async move { me.run().await });
    }

    /// Stops the loop and any pending connect, waiting (bounded) for them to finish.
    pub async fn shutdown(&self, timeout: Duration) {
        self.shutdown.cancel();
        self.tasks.close();
        let _ = tokio::time::timeout(timeout, self.tasks.wait()).await;
    }

    /// Projects were added or removed: bind and unbind on the next turn of the loop.
    pub fn projects_changed(&self) {
        self.projects_dirty.store(true, Ordering::SeqCst);
        self.wake.notify_one();
    }

    fn set_live(&self, mode: Mode, problem: Option<&str>) {
        if let Ok(mut l) = self.live.lock() {
            l.mode = mode;
            l.problem = problem.map(str::to_owned);
        }
    }

    /// Sets the live state only if `a` is still current.
    fn set_live_for(&self, a: &Attempt, mode: Mode, problem: Option<&str>) {
        if self.still(a) {
            self.set_live(mode, problem);
        }
    }

    fn live(&self) -> Live {
        self.live.lock().map(|l| l.clone()).unwrap_or(Live {
            mode: Mode::Off,
            problem: None,
        })
    }

    fn connect_view(&self) -> Option<ConnectView> {
        self.connect
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|e| e.view.clone()))
    }

    fn update_connect(&self, connect_id: &str, status: ConnectStatus, message: Option<&str>) {
        if let Ok(mut g) = self.connect.lock() {
            if let Some(e) = g.as_mut().filter(|e| e.view.connect_id == connect_id) {
                // Once an attempt has ended, it stays ended.
                if e.view.status.is_final() {
                    return;
                }
                e.view.status = status;
                e.view.message = message.map(str::to_owned);
                if status.is_final() {
                    e.view.install_url = None;
                    e.cancel.cancel();
                }
            }
        }
    }

    /// `brain.github.status`: connection, bound repositories, last event and any problem, for
    /// the current seat.
    pub fn status(&self) -> BrainResult<Value> {
        let seat = self.brain.github_seat_key();
        let (st, repos) = match &seat {
            Some(seat) => (
                self.store().gh_state(seat)?,
                self.store().gh_bindings(seat)?,
            ),
            None => (
                GhState {
                    cursor: "0".into(),
                    ..GhState::default()
                },
                Vec::new(),
            ),
        };
        let live = self.live();
        let connected = st.installation_id.is_some();
        let mode = if connected { live.mode } else { Mode::Off };
        let problem = if connected {
            live.problem.clone().or(st.problem.clone())
        } else {
            st.problem.clone()
        };
        Ok(json!({
            "connected": connected,
            "installation_id": st.installation_id,
            "connected_at_ms": st.connected_at_ms,
            "repos": repos.iter().map(|b| json!({
                "project_id": b.project_id,
                "project_name": b.project_name,
                "repo": b.repo,
                "repo_id": b.repo_id,
                "bound": b.bound_at_ms.is_some() && b.problem.is_none(),
                "problem": b.problem,
            })).collect::<Vec<_>>(),
            "last_event_at_ms": st.last_event_at_ms,
            "last_sync_at_ms": st.last_sync_at_ms,
            "updates": mode,
            "problem": problem,
            "connect": self.connect_view(),
        }))
    }

    // ── connect ─────────────────────────────────────────────────────────────────────────

    /// `brain.github.connect.start`: asks for an install link bound to a loopback port and
    /// waits for the browser to hand back the ticket. Returns the link to open (or that a code
    /// must be typed). A pending attempt is returned as is.
    pub async fn connect_start(self: &Arc<Self>) -> BrainResult<Value> {
        if let Some(v) = self
            .connect_view()
            .filter(|v| v.status == ConnectStatus::Waiting)
        {
            return to_json(&v);
        }
        let connect_id = format!("ghc-{}", uuid::Uuid::new_v4().simple());
        let fail = |message: &str| ConnectView {
            connect_id: connect_id.clone(),
            status: ConnectStatus::Failed,
            install_url: None,
            expires_at_ms: None,
            needs_code: false,
            message: Some(message.to_owned()),
        };
        let failed = |message: &str| {
            let v = fail(message);
            self.put_connect(v.clone(), CancellationToken::new());
            to_json(&v)
        };
        // A stale attempt (reset, another seat) records nothing: the state it would write
        // belongs to nobody now, and must not overwrite a newer attempt.
        let stale_view = || to_json(&fail(copy::CANCELLED));
        if let Err(e) = self.brain.check_can_use(crate::engine::Engine::Full) {
            return failed(plain(&e));
        }
        let Some(a) = self.attempt() else {
            return failed(copy::SIGN_IN);
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.ok();
        if !self.still(&a) {
            return stale_view();
        }
        let port = listener
            .as_ref()
            .and_then(|l| l.local_addr().ok())
            .map(|a| a.port())
            .filter(|p| *p >= 1024);
        let listener = listener.filter(|_| port.is_some());
        // Tamma's own port while it listens: a turn starting meanwhile keeps commands off it.
        let registered = port.map(tamma_core::tamma_ports::register_tamma_port);
        let install = match self.client_for(&a) {
            Ok(c) => self.guarded(&a, c.github_install(port)).await,
            Err(e) => Err(e),
        };
        // Signed out, another seat or a reset while asking: nothing is kept.
        if !self.still(&a) {
            return stale_view();
        }
        let install = match install {
            Ok(i) => i,
            Err(e) => {
                tracing::debug!(code = %e.stable_code(), "github install link failed");
                return failed(plain(&e));
            }
        };
        let deadline_ms = install
            .expires_at_ms
            .min(now_ms() + self.cfg.connect_timeout.as_millis() as u64);
        let view = ConnectView {
            connect_id: connect_id.clone(),
            status: ConnectStatus::Waiting,
            install_url: Some(install.install_url),
            expires_at_ms: Some(deadline_ms),
            needs_code: listener.is_none(),
            message: None,
        };
        let cancel = a.cancel.child_token();
        // Stored only if the attempt is still current, checked under the same lock a reset
        // takes to clear it: either the reset sees this entry and ends it, or it already
        // happened and nothing is stored.
        {
            let Ok(mut g) = self.connect.lock() else {
                return stale_view();
            };
            if !self.still(&a) {
                return stale_view();
            }
            if let Some(old) = g.take() {
                old.cancel.cancel();
            }
            *g = Some(ConnectEntry {
                view: view.clone(),
                cancel: cancel.clone(),
            });
        }
        // Timed locally (monotonic): a clock that disagrees with the gateway's cannot end the
        // attempt early or keep it open past the state's own 10 minutes.
        let wait = self.cfg.connect_timeout;
        let me = self.clone();
        // The listener logs where whoever started the attempt logs.
        self.tasks.spawn(
            async move {
                let _registered = registered;
                me.await_ticket(listener, connect_id, cancel, wait, a).await;
            }
            .with_current_subscriber(),
        );
        to_json(&view)
    }

    fn put_connect(&self, view: ConnectView, cancel: CancellationToken) {
        if let Ok(mut g) = self.connect.lock() {
            if let Some(old) = g.take() {
                old.cancel.cancel();
            }
            *g = Some(ConnectEntry { view, cancel });
        }
    }

    async fn await_ticket(
        self: Arc<Self>,
        listener: Option<TcpListener>,
        connect_id: String,
        cancel: CancellationToken,
        wait: Duration,
        a: Attempt,
    ) {
        let deadline = tokio::time::sleep(wait);
        tokio::pin!(deadline);
        let mut accept_errors = 0u32;
        // Each connection's request is read on its own, so one that says nothing (anything on
        // this computer may connect) never holds up the browser's. Dropped with this loop.
        let mut readers: Readers<(TcpStream, Option<String>)> =
            Readers::new(descriptors::listeners().clone());
        let refusals = RefusalLog::new(REFUSAL_LOG_INTERVAL);
        let untaken = RefusalLog::new(REFUSAL_LOG_INTERVAL);
        loop {
            let accepted = async {
                match &listener {
                    Some(l) => l.accept().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = &mut deadline => {
                    self.update_connect(&connect_id, ConnectStatus::Expired, Some(copy::EXPIRED));
                    break;
                }
                joined = readers.next(), if !readers.is_empty() => {
                    // A reader dropped for newer connections has nothing to answer.
                    let Some((mut stream, ticket)) = joined else {
                        continue;
                    };
                    if !self.still(&a) {
                        break;
                    }
                    let Some(ticket) = ticket else {
                        // Recorded without the request: it may hold anything.
                        if let Some(refused) = refusals.refused(Instant::now()) {
                            log_refusals(refused, 0);
                        }
                        let _ = reply(&mut stream, 404, "Not found", "This page isn't part of Tamma Desktop.").await;
                        continue;
                    };
                    self.update_connect(&connect_id, ConnectStatus::Confirming, None);
                    match self.confirm(&ticket, &a).await {
                        Ok(()) => {
                            let _ = reply(&mut stream, 200, "GitHub is connected",
                                "You can close this tab and go back to Tamma Desktop.").await;
                            self.update_connect(&connect_id, ConnectStatus::Connected, None);
                            break;
                        }
                        // Anything on this computer can send a well-shaped ticket here, so no
                        // answer to one ends the attempt: a ticket the gateway refuses (stale
                        // tab, someone else's link, made up), and an error confirming it (rate
                        // limited, gateway down, offline, signed out) alike. The attempt keeps
                        // waiting with the reason, until the real one arrives, is typed, or
                        // the attempt expires.
                        Err(message) => {
                            let status = if code_refused(message) { 403 } else { 502 };
                            if let Some(not_taken) = untaken.refused(Instant::now()) {
                                log_refusals(0, not_taken);
                            }
                            let _ = reply(&mut stream, status, "Couldn't finish connecting",
                                "Go back to Tamma Desktop to try again.").await;
                            self.note_connect(&connect_id, message);
                        }
                    }
                }
                conn = accepted => {
                    match conn {
                        Ok((mut stream, _)) => {
                            accept_errors = 0;
                            // With no place for it, the connection is closed unread.
                            let _ = readers.add(async move {
                                let ticket = read_ticket(&mut stream).await;
                                (stream, ticket)
                            });
                        }
                        Err(_) => {
                            // No tight loop on a failing listener; after many failures in a
                            // row the person can still type the code.
                            accept_errors += 1;
                            if accept_errors >= 50 {
                                self.set_needs_code(&connect_id);
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }
            }
        }
        log_refusals(refusals.take_unlogged(), untaken.take_unlogged());
    }

    /// Back to waiting, with a note on why the last code was refused.
    fn note_connect(&self, connect_id: &str, message: &str) {
        if let Ok(mut g) = self.connect.lock() {
            if let Some(e) = g
                .as_mut()
                .filter(|e| e.view.connect_id == connect_id && !e.view.status.is_final())
            {
                e.view.status = ConnectStatus::Waiting;
                e.view.message = Some(message.to_owned());
            }
        }
    }

    /// The loopback listener gave up: the person types the code instead.
    fn set_needs_code(&self, connect_id: &str) {
        if let Ok(mut g) = self.connect.lock() {
            if let Some(e) = g
                .as_mut()
                .filter(|e| e.view.connect_id == connect_id && !e.view.status.is_final())
            {
                e.view.needs_code = true;
            }
        }
    }

    /// Confirms a ticket for the attempt's seat and records the installation under that seat.
    /// Nothing is sent or stored once the attempt is no longer current. Errors are plain
    /// English.
    async fn confirm(&self, ticket: &str, a: &Attempt) -> Result<(), &'static str> {
        if !self.still(a) {
            return Err(copy::CANCELLED);
        }
        // Tamma AI off, signed out or not set up: nothing is sent.
        let client = confirmation_client(
            self.brain.check_can_use(crate::engine::Engine::Full),
            || self.client_for(a),
        )?;
        let resp = self.guarded(a, client.github_confirm(ticket)).await;
        if !self.still(a) {
            return Err(copy::CANCELLED);
        }
        let resp = resp.map_err(|e| {
            tracing::debug!(code = %e.stable_code(), "github install confirmation failed");
            confirm_message(&e)
        })?;
        let w = self.writer(a);
        let applied = w
            .set_installation(Some(resp.installation_id), now_ms())
            .and_then(|ok| Ok(ok && w.set_problem(None)?))
            .map_err(|_| copy::FAILED)?;
        if !applied {
            return Err(copy::CANCELLED);
        }
        self.set_live_for(a, Mode::Live, None);
        self.reconcile_due.store(true, Ordering::SeqCst);
        self.projects_changed();
        Ok(())
    }

    /// `brain.github.connect.code`: the code GitHub's page showed (no loopback listener).
    pub async fn connect_code(&self, code: &str) -> BrainResult<Value> {
        let pending = self
            .connect_view()
            .filter(|v| !v.status.is_final())
            .map(|v| v.connect_id);
        // Without a browser attempt to go back to, a refused code ends this one.
        let standalone = pending.is_none();
        let connect_id = match pending {
            Some(id) => id,
            None => {
                let id = format!("ghc-{}", uuid::Uuid::new_v4().simple());
                self.put_connect(
                    ConnectView {
                        connect_id: id.clone(),
                        status: ConnectStatus::Waiting,
                        install_url: None,
                        expires_at_ms: None,
                        needs_code: true,
                        message: None,
                    },
                    CancellationToken::new(),
                );
                id
            }
        };
        let Some(ticket) = normalize_ticket(code) else {
            // Recorded on the attempt, so status shows why (it keeps waiting for a good code).
            if standalone {
                self.update_connect(&connect_id, ConnectStatus::Failed, Some(copy::CODE_SHAPE));
            } else {
                self.note_connect(&connect_id, copy::CODE_SHAPE);
            }
            return to_json(&self.connect_view());
        };
        let outcome = match (
            self.brain.check_can_use(crate::engine::Engine::Full),
            self.attempt(),
        ) {
            (Err(e), _) => Err(plain(&e)),
            (Ok(()), None) => Err(copy::SIGN_IN),
            (Ok(()), Some(a)) => {
                self.update_connect(&connect_id, ConnectStatus::Confirming, None);
                self.confirm(&ticket, &a).await
            }
        };
        match outcome {
            Ok(()) => self.update_connect(&connect_id, ConnectStatus::Connected, None),
            Err(m) if code_refused(m) && !standalone => self.note_connect(&connect_id, m),
            Err(m) => self.update_connect(&connect_id, ConnectStatus::Failed, Some(m)),
        }
        to_json(&self.connect_view())
    }

    /// `brain.github.connect.cancel`.
    pub fn connect_cancel(&self) -> BrainResult<Value> {
        let mut cancelled = false;
        if let Ok(mut g) = self.connect.lock() {
            if let Some(e) = g.as_mut() {
                if matches!(e.view.status, ConnectStatus::Waiting) {
                    e.cancel.cancel();
                    e.view.status = ConnectStatus::Cancelled;
                    e.view.install_url = None;
                    e.view.message = Some(copy::CANCELLED.into());
                    cancelled = true;
                }
            }
        }
        let mut v = self.status()?;
        v["cancelled"] = json!(cancelled);
        Ok(v)
    }

    /// `brain.github.disconnect`: stops updates, unbinds this seat's repositories and forgets
    /// the local state. The installation itself stays on GitHub until the user uninstalls the
    /// app there.
    pub async fn disconnect(&self) -> BrainResult<Value> {
        // The repositories are bound to the other computer's seat.
        self.brain.refuse_if_borrowed()?;
        let _ = self.connect_cancel();
        let _sync = self.sync_lock.lock().await;
        let mut unbound = 0usize;
        // With Tamma AI off nothing is sent: the bindings then lapse on their own (30 days).
        let a = match self.brain.check_can_use(crate::engine::Engine::Full) {
            Ok(()) => self.attempt(),
            Err(_) => None,
        };
        if let Some(a) = &a {
            let a = a.clone();
            let bindings = self.store().gh_bindings(&a.seat)?;
            let pairs: HashSet<(u64, u64)> = bindings
                .iter()
                .filter(|b| b.bound_at_ms.is_some())
                .filter_map(|b| Some((b.installation_id?, b.repo_id?)))
                .collect();
            if let Ok(client) = self.client_for(&a) {
                for (inst, repo) in pairs {
                    if !self.still(&a) {
                        break;
                    }
                    match tokio::time::timeout(
                        Duration::from_secs(10),
                        self.guarded(&a, client.github_unbind(inst, repo)),
                    )
                    .await
                    {
                        Ok(Ok(_)) => unbound += 1,
                        Ok(Err(e)) => {
                            tracing::debug!(code = %e.stable_code(), "github unbind failed")
                        }
                        Err(_) => tracing::debug!("github unbind timed out"),
                    }
                }
            }
        }
        // Forget only what this disconnect was for: if another seat took over meanwhile, its
        // state stays.
        if a.as_ref().is_none_or(|a| self.still(a)) {
            self.store().gh_reset()?;
        }
        let mut v = self.status()?;
        v["unbound"] = json!(unbound);
        Ok(v)
    }

    /// `brain.github.sync`: re-check bindings now.
    pub fn sync_now(&self) -> BrainResult<Value> {
        self.projects_changed();
        self.status()
    }

    // ── bindings ────────────────────────────────────────────────────────────────────────

    /// Binds every GitHub project for the current seat, unbinds removed ones. Returns whether
    /// to retry soon (the gateway could not be reached for some of them).
    pub async fn sync_bindings(&self) -> BrainResult<bool> {
        match self.attempt() {
            Some(a) => self.sync_bindings_for(&a).await,
            None => Ok(false),
        }
    }

    /// [`Self::sync_bindings`] for one attempt: it stops (`Cancelled`) at the first step after
    /// a reset or a seat change, before sending anything else.
    async fn sync_bindings_for(&self, a: &Attempt) -> BrainResult<bool> {
        let _g = self.sync_lock.lock().await;
        self.check(a)?;
        let w = self.writer(a);
        let st = self.store().gh_state(&a.seat)?;
        let Some(local_inst) = st.installation_id else {
            return Ok(false);
        };
        let host = self.host.clone();
        let projects = self
            .guarded(a, async {
                tokio::task::spawn_blocking(move || host.github_projects())
                    .await
                    .map_err(|_| BrainClientError::Local("project lookup failed".into()))
            })
            .await?;
        self.check(a)?;
        let existing = self.store().gh_bindings(&a.seat)?;
        let client = self.client_for(a)?;
        let wanted: HashSet<&str> = projects.iter().map(|p| p.project_id.as_str()).collect();

        // Projects that are gone: forget them locally, unbind their repo if no other project
        // still uses it.
        let mut to_unbind: Vec<(u64, u64)> = Vec::new();
        for b in existing
            .iter()
            .filter(|b| !wanted.contains(b.project_id.as_str()))
        {
            w.delete_binding(&b.project_id)?;
            if let (Some(inst), Some(repo), Some(_)) = (b.installation_id, b.repo_id, b.bound_at_ms)
            {
                to_unbind.push((inst, repo));
            }
        }

        let mut tenant: Option<Vec<u64>> = None;
        let mut results: HashMap<u64, Result<u64, (&'static str, bool)>> = HashMap::new();
        let mut retry_soon = false;
        for p in &projects {
            let prev = existing.iter().find(|b| b.project_id == p.project_id);
            let known = prev
                .filter(|b| b.repo.eq_ignore_ascii_case(&p.repo))
                .and_then(|b| b.repo_id);
            let repo_id = match known {
                Some(id) => Ok(id),
                None => {
                    let host = self.host.clone();
                    let (pid, repo) = (p.project_id.clone(), p.repo.clone());
                    let r = self
                        .guarded(a, async {
                            Ok(
                                tokio::task::spawn_blocking(move || host.repo_id(&pid, &repo))
                                    .await
                                    .unwrap_or_else(|_| Err(copy::FAILED.to_owned())),
                            )
                        })
                        .await?;
                    self.check(a)?;
                    r
                }
            };
            let mut row = GhBinding {
                project_id: p.project_id.clone(),
                project_name: p.project_name.clone(),
                repo: p.repo.clone(),
                repo_id: None,
                installation_id: None,
                bound_at_ms: None,
                problem: None,
            };
            let repo_id = match repo_id {
                Ok(id) => id,
                Err(reason) => {
                    row.problem = Some(reason);
                    w.put_binding(&row)?;
                    continue;
                }
            };
            row.repo_id = Some(repo_id);
            if let std::collections::hash_map::Entry::Vacant(slot) = results.entry(repo_id) {
                let mut candidates: Vec<u64> = Vec::new();
                for c in [prev.and_then(|b| b.installation_id), Some(local_inst)]
                    .into_iter()
                    .flatten()
                {
                    if !candidates.contains(&c) {
                        candidates.push(c);
                    }
                }
                let outcome = self
                    .bind_one(a, &client, repo_id, &mut candidates, &mut tenant)
                    .await?;
                slot.insert(outcome);
            }
            match results.get(&repo_id) {
                Some(Ok(inst)) => {
                    row.installation_id = Some(*inst);
                    row.bound_at_ms = Some(now_ms());
                }
                Some(Err((reason, transient))) => {
                    retry_soon |= *transient;
                    // A transient failure keeps the earlier binding (it lapses only after 30
                    // days); a refusal clears it.
                    if *transient {
                        if let Some(prev) = prev.filter(|b| b.repo_id == Some(repo_id)) {
                            row.installation_id = prev.installation_id;
                            row.bound_at_ms = prev.bound_at_ms;
                        }
                    }
                    row.problem = Some((*reason).to_owned());
                }
                None => {}
            }
            w.put_binding(&row)?;
        }

        for (inst, repo) in to_unbind {
            if results.contains_key(&repo) {
                continue;
            }
            self.check(a)?;
            match self.guarded(a, client.github_unbind(inst, repo)).await {
                Err(BrainClientError::Cancelled) => return Err(stale()),
                Ok(_) => {}
                Err(e) if e.http_status() == Some(404) => {}
                Err(e) => tracing::debug!(code = %e.stable_code(), "github unbind failed"),
            }
        }
        self.check(a)?;
        w.set_last_sync(now_ms())?;
        Ok(retry_soon)
    }

    /// Tries each installation until one binds the repository (`201`). `403`/`404` move on to
    /// the next one (the tenant's other installations are fetched once, lazily). The outer
    /// error is `Cancelled` when the attempt went stale; the inner one is a plain reason and
    /// whether it is temporary.
    async fn bind_one(
        &self,
        a: &Attempt,
        client: &crate::client::RemoteWorkflowBrain,
        repo_id: u64,
        candidates: &mut Vec<u64>,
        tenant: &mut Option<Vec<u64>>,
    ) -> BrainResult<Result<u64, (&'static str, bool)>> {
        let mut last: (&'static str, bool) = (copy::NOT_INSTALLED, false);
        let mut i = 0;
        loop {
            if i == candidates.len() {
                if tenant.is_none() {
                    self.check(a)?;
                    let listed = self.guarded(a, client.github_installations()).await;
                    if matches!(listed, Err(BrainClientError::Cancelled)) {
                        return Err(stale());
                    }
                    self.check(a)?;
                    *tenant = Some(match listed {
                        Ok(r) => r.installation_ids,
                        Err(e) => {
                            tracing::debug!(code = %e.stable_code(), "github installations failed");
                            // A refusal means there are none to try; anything else is
                            // temporary: keep what is bound and try again soon.
                            match e.http_status() {
                                Some(400..=499) if e.http_status() != Some(429) => Vec::new(),
                                _ => return Ok(Err((plain(&e), true))),
                            }
                        }
                    });
                    for id in tenant.iter().flatten() {
                        if !candidates.contains(id) {
                            candidates.push(*id);
                        }
                    }
                }
                if i == candidates.len() {
                    return Ok(Err(last));
                }
            }
            let inst = candidates[i];
            i += 1;
            self.check(a)?;
            let bound = self.guarded(a, client.github_bind(inst, repo_id)).await;
            if matches!(bound, Err(BrainClientError::Cancelled)) {
                return Err(stale());
            }
            self.check(a)?;
            match bound {
                Ok(_) => return Ok(Ok(inst)),
                Err(e) => {
                    tracing::debug!(code = %e.stable_code(), "github bind refused");
                    match e.http_status() {
                        Some(403) if e.stable_code() == ENTITLEMENT_REQUIRED => {
                            return Ok(Err((copy::SEAT, false)))
                        }
                        Some(403) => last = (copy::NOT_INSTALLED, false),
                        Some(404) => last = (copy::NOT_IN_APP, false),
                        _ => return Ok(Err((plain(&e), true))),
                    }
                }
            }
        }
    }

    // ── events ──────────────────────────────────────────────────────────────────────────

    async fn pause(&self, d: Duration) {
        tokio::select! {
            _ = self.shutdown.cancelled() => {}
            _ = self.wake.notified() => {}
            _ = tokio::time::sleep(d) => {}
        }
    }

    fn backoff(&self, failures: u32, retry_after_ms: Option<u64>) -> Duration {
        let exp = self
            .cfg
            .backoff_base
            .saturating_mul(1u32 << failures.min(16))
            .min(self.cfg.backoff_max);
        let jitter = Duration::from_millis(now_ms() % (exp.as_millis() as u64 / 4 + 1));
        let d = exp + jitter;
        match retry_after_ms {
            Some(ms) => d.max(Duration::from_millis(ms)),
            None => d,
        }
    }

    async fn run(self: Arc<Self>) {
        let mut next_sync = tokio::time::Instant::now();
        let mut failures: u32 = 0;
        let mut timeouts: u32 = 0;
        let mut plain_until: Option<tokio::time::Instant> = None;
        while !self.shutdown.is_cancelled() {
            let Some(a) = self.attempt() else {
                self.set_live(Mode::Off, None);
                self.pause(self.cfg.idle_check).await;
                continue;
            };
            let connected = self
                .store()
                .gh_state(&a.seat)
                .map(|s| s.installation_id.is_some())
                .unwrap_or(false);
            if !connected {
                self.set_live_for(&a, Mode::Off, None);
                self.pause(self.cfg.idle_check).await;
                continue;
            }
            if let Err(e) = self.brain.check_can_use(crate::engine::Engine::Full) {
                self.set_live_for(&a, Mode::Paused, Some(plain(&e)));
                self.pause(self.cfg.idle_check).await;
                continue;
            }
            let now = tokio::time::Instant::now();
            if self.projects_dirty.swap(false, Ordering::SeqCst) || now >= next_sync {
                next_sync = match self.sync_bindings_for(&a).await {
                    Ok(false) => now + self.cfg.sync_every,
                    Ok(true) => now + self.cfg.sync_retry,
                    Err(e) => {
                        tracing::debug!(code = %e.stable_code(), "github binding sync stopped");
                        now + self.cfg.sync_retry
                    }
                };
                if !self.still(&a) {
                    continue;
                }
            }
            if self.reconcile_due.swap(false, Ordering::SeqCst) {
                self.reconcile_all(&a).await;
                if !self.still(&a) {
                    continue;
                }
            }
            // The cursor is read only now, under the attempt's seat, after the checks above.
            let cursor = match self.store().gh_state(&a.seat) {
                Ok(s) if s.installation_id.is_some() => s.cursor,
                _ => continue,
            };
            let plain_mode = interval_active(plain_until, tokio::time::Instant::now());
            if !plain_mode {
                plain_until = None;
            }
            let wait_s = if plain_mode { 0 } else { self.cfg.long_wait_s };
            if !self.still(&a) {
                continue;
            }
            let polled = async {
                let client = self.client_for(&a)?;
                client.github_events(&cursor, wait_s).await
            };
            // A held request gives way to project changes and new connections: nothing is
            // lost, since unacknowledged events are returned again by the next request.
            let result = tokio::select! {
                // Shutdown and a reset always win over an answer that is ready at the same time.
                biased;
                _ = self.shutdown.cancelled() => break,
                _ = a.cancel.cancelled() => continue,
                _ = self.wake.notified() => continue,
                r = polled => r,
            };
            // A reset or another seat while the request was out: drop the answer.
            if !self.still(&a) {
                continue;
            }
            match result {
                Ok(resp) => {
                    failures = 0;
                    if !plain_mode {
                        timeouts = 0;
                    }
                    self.set_live_for(
                        &a,
                        if plain_mode {
                            Mode::Interval
                        } else {
                            Mode::Live
                        },
                        None,
                    );
                    if let Err(e) = self.handle_events(resp, &a).await {
                        tracing::debug!(code = %e.stable_code(), "github events not recorded");
                    }
                    if plain_mode {
                        self.pause(self.cfg.plain_interval).await;
                    }
                }
                Err(e) => {
                    tracing::debug!(code = %e.stable_code(), "github events poll failed");
                    let code = e.stable_code();
                    if matches!(e, BrainClientError::Cancelled) {
                        continue;
                    }
                    if e.is_unauthorized() {
                        self.set_live_for(&a, Mode::Paused, Some(copy::SIGN_IN_AGAIN));
                        self.pause(self.cfg.idle_check).await;
                        continue;
                    }
                    if code == ENTITLEMENT_REQUIRED {
                        self.set_live_for(&a, Mode::Paused, Some(copy::SEAT));
                        self.pause(self.cfg.idle_check.saturating_mul(10)).await;
                        continue;
                    }
                    if !plain_mode
                        && matches!(&e, BrainClientError::Transport(r) if r.contains("timed out"))
                    {
                        timeouts += 1;
                        if timeouts >= self.cfg.timeouts_before_plain {
                            timeouts = 0;
                            plain_until = Some(tokio::time::Instant::now() + self.cfg.plain_for);
                            self.set_live_for(&a, Mode::Interval, None);
                            continue;
                        }
                    }
                    self.set_live_for(&a, Mode::Retrying, Some(plain(&e)));
                    let d = self.backoff(failures, e.retry_after_ms());
                    failures = failures.saturating_add(1);
                    self.pause(d).await;
                }
            }
        }
    }

    async fn reconcile_all(&self, a: &Attempt) {
        if !self.still(a) {
            return;
        }
        let Ok(bindings) = self.store().gh_bindings(&a.seat) else {
            return;
        };
        let ids: Vec<String> = bindings
            .into_iter()
            .filter(|b| b.repo_id.is_some())
            .map(|b| b.project_id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let host = self.host.clone();
        let _ = tokio::task::spawn_blocking(move || host.reconcile(&ids)).await;
    }

    /// Routes one answer for attempt `a`: installation changes first, then each event to the
    /// projects bound to its repositories, then the cursor (acknowledged on the next request).
    /// An answer for an attempt that is no longer current changes nothing.
    pub async fn handle_events(&self, resp: EventsResponse, a: &Attempt) -> BrainResult<()> {
        self.check(a)?;
        let w = self.writer(a);
        let EventsResponse {
            events,
            cursor,
            gap,
        } = resp;
        let mut batch: Vec<(String, GitHubEvent)> = Vec::new();
        let mut latest: Option<u64> = None;
        for ev in events {
            latest = Some(latest.unwrap_or(0).max(ev.received_at_ms.max(1)));
            self.apply_installation_change(&ev, a, &w)?;
            let bindings = self.store().gh_bindings(&a.seat)?;
            for repo in ev.repo_ids() {
                for b in bindings.iter().filter(|b| b.repo_id == Some(repo)) {
                    batch.push((b.project_id.clone(), ev.clone()));
                }
            }
        }
        if !batch.is_empty() {
            let host = self.host.clone();
            tokio::task::spawn_blocking(move || host.deliver(&batch))
                .await
                .map_err(|_| BrainClientError::Local("event delivery failed".into()))?;
        }
        if gap {
            self.reconcile_all(a).await;
        }
        self.check(a)?;
        w.set_cursor(&cursor)?;
        if let Some(at) = latest {
            w.set_last_event(at)?;
        }
        Ok(())
    }

    fn apply_installation_change(
        &self,
        ev: &GitHubEvent,
        a: &Attempt,
        w: &GhWriter<'_>,
    ) -> BrainResult<()> {
        let store = self.store();
        match (ev.event.as_str(), ev.action.as_deref()) {
            ("installation", Some(action @ ("deleted" | "suspend"))) => {
                let message = if action == "deleted" {
                    copy::UNINSTALLED
                } else {
                    copy::SUSPENDED
                };
                for mut b in store.gh_bindings(&a.seat)? {
                    if b.installation_id == Some(ev.installation_id) {
                        if action == "deleted" {
                            b.installation_id = None;
                            b.bound_at_ms = None;
                        }
                        b.problem = Some(message.into());
                        w.put_binding(&b)?;
                    }
                }
                let st = store.gh_state(&a.seat)?;
                if st.installation_id == Some(ev.installation_id) {
                    if action == "deleted" {
                        let other = store
                            .gh_bindings(&a.seat)?
                            .into_iter()
                            .find_map(|b| b.installation_id.filter(|_| b.bound_at_ms.is_some()));
                        w.set_installation(other, st.connected_at_ms.unwrap_or_else(now_ms))?;
                    }
                    w.set_problem(Some(message))?;
                }
            }
            ("installation", Some("unsuspend" | "new_permissions_accepted"))
            | ("installation_repositories", Some("added")) => {
                w.set_problem(None)?;
                self.projects_dirty.store(true, Ordering::SeqCst);
            }
            ("installation_repositories", Some("removed")) => {
                for mut b in store.gh_bindings(&a.seat)? {
                    if b.repo_id.is_some_and(|r| ev.repos_removed.contains(&r)) {
                        b.bound_at_ms = None;
                        b.problem = Some(copy::REMOVED.into());
                        w.put_binding(&b)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

// ── loopback listener ───────────────────────────────────────────────────────────────────────

/// Reads one request head and returns the ticket from `GET /github/linked?ticket=XXXXX-XXXXX`,
/// or `None` for anything else. A connection gets [`READ_WINDOW`] from when it was accepted to
/// send its whole head, whether it sends nothing or a byte at a time. A head past 8 KiB is
/// refused; it is read a kilobyte at a time, so up to a kilobyte past that is read first.
async fn read_ticket(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let read = async {
        loop {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.windows(2).any(|w| w == b"\n\n") {
                return Some(());
            }
            if buf.len() > 8 * 1024 {
                return None;
            }
        }
    };
    tokio::time::timeout(READ_WINDOW, read).await.ok()??;
    let head = String::from_utf8_lossy(&buf);
    let line = head.lines().next()?;
    let mut parts = line.split(' ');
    let (method, target) = (parts.next()?, parts.next()?);
    if method != "GET" {
        return None;
    }
    let (path, query) = target.split_once('?')?;
    if path != LOOPBACK_PATH {
        return None;
    }
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix("ticket="))
        .and_then(normalize_ticket)
}

/// Loopback connections read at once while connecting; past this the oldest go first (the ones
/// closest to the end of their [`READ_WINDOW`]). A reader is a task and a socket, so the limit is
/// set well above what a browser needs while keeping a flood's cost bounded. The process's shared
/// descriptor budget bounds them too, with every other listener's.
const MAX_LOOPBACK_READERS: usize = 256;
/// How long a connection has, from when it was accepted, to send its whole request head.
const READ_WINDOW: Duration = Duration::from_secs(2);
/// At most one log line per this long for each kind of request the callback refused.
const REFUSAL_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// A reader's task and its socket's place in the shared descriptor budget.
struct Reader {
    task: tokio::task::AbortHandle,
    _place: Permit,
}

/// The connections being read while connecting. A reader holds its place (under
/// [`MAX_LOOPBACK_READERS`] and in the shared budget) until it is joined, finished or not, since
/// a finished reader's socket waits in its output; or until it is dropped for a newer one, which
/// takes its place, so no other listener can take it meanwhile.
struct Readers<T> {
    set: tokio::task::JoinSet<T>,
    /// Every reader not yet joined, oldest first.
    held: VecDeque<Reader>,
    budget: Arc<Budget>,
}

impl<T: Send + 'static> Readers<T> {
    fn new(budget: Arc<Budget>) -> Self {
        Self {
            set: tokio::task::JoinSet::new(),
            held: VecDeque::new(),
            budget,
        }
    }

    fn is_empty(&self) -> bool {
        self.set.is_empty()
    }

    /// Readers holding a place, finished or not.
    #[cfg(test)]
    fn holding(&self) -> usize {
        self.held.len()
    }

    /// Starts `read` in a free place under the limit, or else in the place of the oldest reader
    /// still reading, whatever it has sent, which is dropped. `false`, and `read` dropped, when
    /// there is neither: every place this holds is a finished reader waiting to be joined.
    fn add(&mut self, read: impl std::future::Future<Output = T> + Send + 'static) -> bool {
        let free = if self.held.len() < MAX_LOOPBACK_READERS {
            self.budget.try_take()
        } else {
            None
        };
        if let Some(place) = free {
            let task = self.set.spawn(read);
            self.held.push_back(Reader {
                task,
                _place: place,
            });
            return true;
        }
        let Some(at) = self.held.iter().position(|r| !r.task.is_finished()) else {
            return false;
        };
        let held = self.held.make_contiguous();
        held[at].task.abort();
        held[at].task = self.set.spawn(read);
        // The newest now, so the last to go.
        held[at..].rotate_left(1);
        true
    }

    /// The next reader to finish, whose place is given back. `None` for one that was dropped.
    async fn next(&mut self) -> Option<T> {
        let joined = self.set.join_next_with_id().await?;
        let id = match &joined {
            Ok((id, _)) => *id,
            Err(e) => e.id(),
        };
        self.held.retain(|r| r.task.id() != id);
        joined.ok().map(|(_, out)| out)
    }
}

/// One line for many refusals, so a flood of them can't grow the log without bound.
fn log_refusals(without_ticket: u64, not_taken: u64) {
    if without_ticket > 0 {
        tracing::warn!(
            refused = without_ticket,
            "github connect callback refused requests without a ticket"
        );
    }
    if not_taken > 0 {
        tracing::warn!(
            refused = not_taken,
            "github connect callback did not take tickets it was sent"
        );
    }
}

/// A short page with no scripts, no external resources and nothing to cache or refer.
async fn reply(
    stream: &mut TcpStream,
    status: u16,
    title: &str,
    text: &str,
) -> std::io::Result<()> {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body style=\"font-family:system-ui,sans-serif;margin:3rem;\"><h1>{title}</h1><p>{text}</p></body></html>"
    );
    let reason = match status {
        200 => "OK",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Bad Gateway",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: text/html; charset=utf-8\r\n\
         cache-control: no-store\r\nreferrer-policy: no-referrer\r\n\
         content-security-policy: default-src 'none'; style-src 'unsafe-inline'\r\n\
         x-content-type-options: nosniff\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.shutdown().await
}

fn to_json<T: Serialize>(v: &T) -> BrainResult<Value> {
    serde_json::to_value(v).map_err(|e| BrainClientError::Local(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` readers that never finish, in a budget with room to spare.
    fn readers(n: usize) -> Readers<()> {
        let mut readers = Readers::new(Budget::new(2 * MAX_LOOPBACK_READERS));
        for _ in 0..n {
            assert!(readers.add(std::future::pending()));
        }
        readers
    }

    /// The task of the reader `at` places from the oldest.
    fn task(readers: &Readers<()>, at: usize) -> tokio::task::AbortHandle {
        readers.held[at].task.clone()
    }

    /// Lets every spawned and aborted task on the current-thread runtime take a turn (Tokio polls
    /// up to 61 tasks per tick, so 256+ readers need several yields).
    async fn settle() {
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn past_the_limit_the_oldest_reader_goes_and_the_newest_is_the_last_to() {
        let mut readers = readers(MAX_LOOPBACK_READERS);
        let (first, second) = (task(&readers, 0), task(&readers, 1));
        assert!(readers.add(std::future::pending()));
        let newest = task(&readers, MAX_LOOPBACK_READERS - 1);
        settle().await;
        assert_eq!(readers.holding(), MAX_LOOPBACK_READERS);
        assert!(first.is_finished(), "the oldest reader was not dropped");
        assert!(!second.is_finished(), "more than one reader went");
        for _ in 1..MAX_LOOPBACK_READERS {
            assert!(readers.add(std::future::pending()));
        }
        settle().await;
        assert!(!newest.is_finished(), "the newest went before an older one");
        assert!(readers.add(std::future::pending()));
        settle().await;
        assert!(newest.is_finished());
    }

    #[tokio::test]
    async fn under_the_limit_no_reader_goes() {
        let mut readers = readers(MAX_LOOPBACK_READERS - 1);
        let first = task(&readers, 0);
        assert!(readers.add(std::future::pending()));
        settle().await;
        assert_eq!(readers.holding(), MAX_LOOPBACK_READERS);
        assert!(!first.is_finished());
    }

    /// A finished reader's socket waits in its output until it is joined, so it holds its place
    /// until then: a flood whose readers finish faster than they are joined can't hold more
    /// sockets than the limit.
    #[tokio::test]
    async fn a_finished_reader_holds_its_place_until_it_is_joined() {
        let mut readers = readers(MAX_LOOPBACK_READERS - 1);
        assert!(readers.add(async {}));
        let oldest = task(&readers, 0);
        settle().await;
        assert!(readers.add(std::future::pending()));
        settle().await;
        assert_eq!(readers.holding(), MAX_LOOPBACK_READERS);
        assert!(
            oldest.is_finished(),
            "a finished reader not yet joined gave up its place"
        );
        let second = task(&readers, 0);
        // Both the finished reader and the aborted oldest reader are ready to join.
        let mut joined = [readers.next().await, readers.next().await];
        joined.sort();
        assert_eq!(joined, [None, Some(())]);
        assert_eq!(readers.holding(), MAX_LOOPBACK_READERS - 1);
        assert!(readers.add(std::future::pending()));
        settle().await;
        assert!(
            !second.is_finished(),
            "a reader went though a place was free"
        );
    }

    #[tokio::test]
    async fn readers_take_their_places_from_the_shared_budget_and_give_them_back_when_joined() {
        let budget = Budget::new(3);
        let mut readers = Readers::new(budget.clone());
        assert!(readers.add(async {}));
        assert!(readers.add(std::future::pending()));
        assert_eq!(budget.in_use(), 2);
        assert_eq!(readers.next().await, Some(()));
        assert_eq!(budget.in_use(), 1);
        drop(readers);
        assert_eq!(budget.in_use(), 0);
    }

    /// With the shared budget spent (by other listeners), a new connection takes the place of
    /// this pool's oldest reader, handed over directly so no other listener can take it first.
    #[tokio::test]
    async fn with_the_budget_spent_a_new_reader_takes_the_oldest_ones_place() {
        let budget = Budget::new(2);
        let mut readers = Readers::new(budget.clone());
        assert!(readers.add(std::future::pending()));
        let _another_listener = budget.try_take().unwrap();
        let oldest = task(&readers, 0);
        assert!(readers.add(std::future::pending()));
        settle().await;
        assert!(oldest.is_finished(), "the oldest reader kept its place");
        assert_eq!(readers.holding(), 1);
        assert_eq!(budget.in_use(), 2);
    }

    /// With the budget spent and every place this pool holds a finished reader waiting to be
    /// joined, a new connection has no place and is closed unread.
    #[tokio::test]
    async fn with_no_place_free_and_no_reader_reading_a_connection_is_closed_unread() {
        let budget = Budget::new(1);
        let mut readers = Readers::new(budget.clone());
        assert!(readers.add(async {}));
        settle().await;
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        assert!(!readers.add(async move {
            drop(tx);
        }));
        assert!(rx.await.is_err(), "the refused read was kept");
        assert_eq!(readers.holding(), 1);
        assert_eq!(readers.next().await, Some(()));
        assert!(
            readers.add(std::future::pending()),
            "a joined reader's place was not free"
        );
    }

    #[test]
    fn gateway_errors_become_plain_english_without_server_text() {
        let e = crate::client::api_error(404, br#"{"code":"not_found","message":"ticket gone"}"#);
        assert_eq!(confirm_message(&e), copy::CODE_USED);
        let e = crate::client::api_error(403, br#"{"code":"forbidden","message":"other seat"}"#);
        assert_eq!(confirm_message(&e), copy::CODE_OTHER);
        let e = crate::client::api_error(
            403,
            br#"{"code":"ENTITLEMENT.TAMMA_AI_REQUIRED","message":"x"}"#,
        );
        assert_eq!(confirm_message(&e), copy::SEAT);
        assert_eq!(
            plain(&BrainClientError::Transport("x".into())),
            copy::OFFLINE
        );
        for m in [
            copy::TURN_ON,
            copy::SIGN_IN_AGAIN,
            copy::NOT_IN_APP,
            copy::UNINSTALLED,
            copy::OFFLINE,
        ] {
            let lower = m.to_lowercase();
            for banned in ["brain", "daemon", "tammad", "orchestrator"] {
                assert!(!lower.contains(banned), "{m}");
            }
        }
    }

    #[test]
    fn cursor_only_moves_forward_and_state_is_kept_per_seat() {
        let store = BrainStore::open_in_memory().unwrap_or_else(|_| unreachable!());
        let w = store.gh_unchecked("seat-a");
        w.set_cursor("5").ok();
        w.set_cursor("3").ok();
        w.set_cursor("not-a-number").ok();
        assert_eq!(
            store.gh_state("seat-a").map(|s| s.cursor).ok().as_deref(),
            Some("5")
        );
        // Another seat sees nothing of it.
        assert_eq!(
            store.gh_state("seat-b").map(|s| s.cursor).ok().as_deref(),
            Some("0")
        );
        w.set_installation(Some(9), 1).ok();
        let stale = store.gh_epoch();
        store.gh_reset().ok();
        // A write that started before the reset is dropped.
        assert_eq!(
            store.gh_at(stale, "seat-a").set_cursor("99").ok(),
            Some(false)
        );
        let st = store.gh_state("seat-a").unwrap_or_default();
        assert_eq!(st.installation_id, None);
        assert_eq!(st.cursor, "0");
        assert_eq!(store.gh_any_state().ok(), Some(false));
    }

    #[test]
    fn seat_keys_need_tenant_and_seat_and_change_with_any_of_them() {
        let seat = |claims: serde_json::Value| {
            [
                "h.",
                &crate::device::b64e(claims.to_string().as_bytes()),
                ".s",
            ]
            .concat()
        };
        let a = seat(serde_json::json!({"tid": "t1", "sub": "s1", "n": 1}));
        let a2 = seat(serde_json::json!({"tid": "t1", "sub": "s1", "n": 2}));
        let other_tenant = seat(serde_json::json!({"tid": "t2", "sub": "s1"}));
        let no_tenant = seat(serde_json::json!({"sub": "s1"}));
        let k = |o: &str, s: &str| seat_key(o, s);
        assert!(k("https://g", &a).is_some());
        assert_eq!(k("https://g", &a), k("https://g", &a2));
        assert_ne!(k("https://g", &a), k("https://g", &other_tenant));
        assert_ne!(k("https://g", &a), k("https://other", &a));
        assert_eq!(k("https://g", &no_tenant), None);
    }
}

#[cfg(test)]
#[path = "../tests/unit/connect_status.rs"]
mod connect_status_tests;
