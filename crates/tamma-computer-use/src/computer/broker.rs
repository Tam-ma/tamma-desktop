//! The governed computer-use broker.
//!
//! * **Leases** bind `(lease_id, process_instance, window_id, controller_thread,
//!   allowed_actions, generation, monotonic_expiry)`. Nothing is inspected, captured or driven
//!   without one, and a lease is only granted by the person for a listed, non-excluded window
//!   on a host that provides kill, pause and capture hooks.
//! * **Refs** (`ax-ref=...`) bind `(session = lease, window_id, snapshot_generation)`.
//! * **Dispatch** re-validates the lease and live window, checks focus, overlays and secure
//!   fields, commits the admission event, re-polls human input, and only then touches the GUI.
//! * **Human input** pauses every active lease immediately (queued actions are held); only an
//!   explicit human resume after scope revalidation continues, and it expires older refs and
//!   queued actions.
//! * **Kill switch** revokes every lease, flushes the queue, releases synthetic pressed state
//!   and records an audited revocation — in that order, even when the audit sink is down.
//! * **Replay** mode refuses every input path; uncertain effects block new control until a
//!   human reconciles them.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::backend::*;
use super::exclusions::{classify, Exclusion};
use super::reconcile::UncertainEffect;
use crate::audit::{lock, AuditEvent, Auditor};
use crate::error::{codes, CuError, ErrorKind, Result};

/// Default and maximum lease lifetimes.
pub const DEFAULT_LEASE_TTL_MS: u64 = 10 * 60 * 1000;
pub const MAX_LEASE_TTL_MS: u64 = 60 * 60 * 1000;
/// Most queued actions.
pub const MAX_QUEUE: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Inspect,
    Capture,
    Press,
    SetValue,
    Pointer,
    Key,
    Scroll,
}

impl ActionKind {
    pub fn is_mutating(self) -> bool {
        !matches!(self, ActionKind::Inspect | ActionKind::Capture)
    }
}

/// The Lawh-selected default for GUI control. Hard exclusions apply in every mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyMode {
    ScopedLeases,
    ConfirmEachMutation,
    IsolatedDesktopOnly,
}

/// Where a request originated. Terminal and script entry points never inherit OS input
/// authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryPoint {
    AgentTool,
    Desktop,
    Terminal,
    Script,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LeaseState {
    Active,
    Paused { reason: String },
    Revoked { reason: String },
    Expired,
}

/// A safety lease.
#[derive(Debug, Clone, Serialize)]
pub struct SafetyLease {
    pub lease_id: String,
    pub process_instance: ProcessInstance,
    pub app_id: String,
    pub window_id: u64,
    pub controller_thread: String,
    pub allowed_actions: BTreeSet<ActionKind>,
    pub generation: u64,
    pub expires_at_ms: u64,
    pub snapshot_generation: u64,
    pub state: LeaseState,
    /// The Desktop draws an active-control border while this is true.
    pub border_visible: bool,
}

/// A lease request (approval comes from the Desktop consent surface).
#[derive(Debug, Clone, Deserialize)]
pub struct LeaseRequest {
    pub window_id: u64,
    pub allowed_actions: Vec<ActionKind>,
    #[serde(default)]
    pub ttl_ms: Option<u64>,
    #[serde(default)]
    pub approved_by_human: bool,
    #[serde(default = "default_entry")]
    pub entry_point: EntryPoint,
}

fn default_entry() -> EntryPoint {
    EntryPoint::AgentTool
}

/// What an action targets.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ActionTarget {
    /// Semantic first.
    Ref { r#ref: String },
    /// Vision fallback: a pixel in a fresh approved-window frame.
    Pixel { x: i32, y: i32, frame_seq: u64 },
    /// Keyboard input to the focused leased window.
    Focused {},
}

/// One requested action.
#[derive(Debug, Clone, Deserialize)]
pub struct ActionRequest {
    pub lease_id: String,
    pub kind: ActionKind,
    pub target: ActionTarget,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub confirmation: Option<String>,
}

#[derive(Debug, Clone)]
struct Queued {
    action_id: String,
    thread_id: String,
    lease_id: String,
    lease_generation: u64,
    kind: ActionKind,
    target: ActionTarget,
    value: Option<String>,
}

#[derive(Debug, Clone)]
struct RefBinding {
    lease_id: String,
    window_id: u64,
    snapshot_generation: u64,
    element: AxElement,
}

#[derive(Debug, Default)]
struct State {
    leases: HashMap<String, SafetyLease>,
    refs: HashMap<String, RefBinding>,
    queue: VecDeque<Queued>,
    confirmations: HashSet<String>,
    frames: HashMap<u64, u64>,
    uncertain: Vec<UncertainEffect>,
    kill_switches: u64,
}

/// Result of one dispatched (or refused) action.
#[derive(Debug, Clone, Serialize)]
pub struct ActionOutcome {
    pub action_id: String,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Kill-switch report.
#[derive(Debug, Clone, Serialize)]
pub struct KillReport {
    pub source: String,
    pub leases_revoked: usize,
    pub queued_flushed: usize,
    pub released: Vec<String>,
    pub release_error: Option<String>,
}

/// Telemetry counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ComputerCounts {
    pub active_leases: usize,
    pub paused_leases: usize,
    pub queued_actions: usize,
    pub uncertain_effects: usize,
    pub kill_switches: u64,
}

/// The broker.
pub struct ComputerUseBroker {
    backend: Arc<dyn DesktopBackend>,
    auditor: Auditor,
    mode: Mutex<SafetyMode>,
    replay: Arc<AtomicBool>,
    state: Mutex<State>,
}

impl std::fmt::Debug for ComputerUseBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComputerUseBroker")
            .field("adapter", &self.backend.adapter())
            .finish_non_exhaustive()
    }
}

fn err(kind: ErrorKind, code: &'static str, msg: impl Into<String>) -> CuError {
    CuError::new(kind, code, msg)
}

impl ComputerUseBroker {
    pub fn new(
        backend: Arc<dyn DesktopBackend>,
        auditor: Auditor,
        mode: SafetyMode,
        replay: Arc<AtomicBool>,
    ) -> Self {
        ComputerUseBroker {
            backend,
            auditor,
            mode: Mutex::new(mode),
            replay,
            state: Mutex::new(State::default()),
        }
    }

    pub fn mode(&self) -> SafetyMode {
        *lock(&self.mode)
    }

    /// Changes the safety mode; queued work stops (it was admitted under the old policy).
    pub fn set_mode(&self, mode: SafetyMode) -> usize {
        *lock(&self.mode) = mode;
        let mut st = lock(&self.state);
        let flushed = st.queue.len();
        st.queue.clear();
        st.confirmations.clear();
        flushed
    }

    pub fn counts(&self) -> ComputerCounts {
        let st = lock(&self.state);
        ComputerCounts {
            active_leases: st
                .leases
                .values()
                .filter(|l| l.state == LeaseState::Active)
                .count(),
            paused_leases: st
                .leases
                .values()
                .filter(|l| matches!(l.state, LeaseState::Paused { .. }))
                .count(),
            queued_actions: st.queue.len(),
            uncertain_effects: st.uncertain.len(),
            kill_switches: st.kill_switches,
        }
    }

    /// Adapter, permissions and hook discovery.
    pub fn capabilities(&self) -> Value {
        let hooks = self.backend.safety_hooks();
        let availability = self.backend.availability();
        json!({
            "adapter": self.backend.adapter(),
            "available": availability.is_ok(),
            "reason": availability.err(),
            "safety_hooks": hooks,
            "control_withheld": !hooks.complete(),
            "isolated_desktop": self.backend.isolated(),
            "mode": self.mode(),
            "semantic_first": true,
            "vision_fallback": "fresh approved-window frame + verified hit test",
        })
    }

    fn guard_replay(&self) -> Result<()> {
        if self.replay.load(Ordering::SeqCst) {
            return Err(err(
                ErrorKind::Forbidden,
                codes::REPLAY_NEVER_INJECTS,
                "replay mode never inspects or injects GUI input",
            ));
        }
        Ok(())
    }

    fn deny(&self, thread_id: &str, window_id: u64, code: &'static str, detail: &str) {
        self.auditor.record(
            AuditEvent::new(
                "COMPUTER_USE.LEASE.DENIED",
                json!({"window_id": window_id, "code": code, "detail": detail}),
            )
            .tag("threadId", thread_id),
        );
    }

    /// Loads outstanding uncertain effects (from crash reconciliation).
    pub fn load_uncertain(&self, outstanding: Vec<UncertainEffect>) {
        lock(&self.state).uncertain = outstanding;
    }

    pub fn uncertain(&self) -> Vec<UncertainEffect> {
        lock(&self.state).uncertain.clone()
    }

    /// A human acknowledges an uncertain effect after checking the GUI.
    pub fn reconcile(&self, action_id: &str, by_human: bool) -> Result<bool> {
        if !by_human {
            return Err(CuError::forbidden(
                codes::UNCERTAIN_EFFECT,
                "uncertain GUI effects are reconciled by a person, never automatically",
            ));
        }
        let mut st = lock(&self.state);
        let before = st.uncertain.len();
        st.uncertain.retain(|u| u.action_id != action_id);
        let removed = st.uncertain.len() != before;
        drop(st);
        if removed {
            self.auditor.record(AuditEvent::new(
                "COMPUTER_USE.EFFECT.RECONCILED",
                json!({"action_id": action_id, "by": "human"}),
            ));
        }
        Ok(removed)
    }

    // ------------------------------------------------------------------ human signals

    /// Applies pending human / environment signals from the adapter.
    fn poll_human(&self, st: &mut State) {
        for signal in self.backend.poll_human() {
            self.apply_signal(st, &signal, "adapter");
        }
    }

    fn apply_signal(&self, st: &mut State, signal: &HumanSignal, source: &str) {
        match signal {
            HumanSignal::MouseMoved { .. } | HumanSignal::KeyPressed => {
                self.pause_all(st, "human_input");
            }
            HumanSignal::ScreenLocked => self.pause_all(st, "screen_locked"),
            HumanSignal::ObserverLost => self.pause_all(st, "observer_lost"),
            HumanSignal::AppRestarted { pid } => {
                let ids: Vec<String> = st
                    .leases
                    .values()
                    .filter(|l| l.process_instance.pid == *pid && is_live(&l.state))
                    .map(|l| l.lease_id.clone())
                    .collect();
                for id in ids {
                    self.revoke(st, &id, "app_restarted");
                }
            }
            HumanSignal::KillSwitch => {
                let _ = self.kill_locked(st, source);
            }
        }
    }

    fn pause_all(&self, st: &mut State, reason: &str) {
        let mut paused = Vec::new();
        for l in st.leases.values_mut() {
            if l.state == LeaseState::Active {
                l.state = LeaseState::Paused {
                    reason: reason.to_owned(),
                };
                paused.push((l.lease_id.clone(), l.controller_thread.clone()));
            }
        }
        for (lease_id, thread) in paused {
            self.auditor.record(
                AuditEvent::new(
                    "COMPUTER_USE.LEASE.PAUSED",
                    json!({"lease_id": lease_id, "reason": reason, "queued_held": st.queue.len()}),
                )
                .tag("threadId", &thread)
                .tag("leaseId", &lease_id),
            );
        }
    }

    fn revoke(&self, st: &mut State, lease_id: &str, reason: &str) {
        let Some(l) = st.leases.get_mut(lease_id) else {
            return;
        };
        if matches!(l.state, LeaseState::Revoked { .. }) {
            return;
        }
        l.state = LeaseState::Revoked {
            reason: reason.to_owned(),
        };
        l.border_visible = false;
        let thread = l.controller_thread.clone();
        st.queue.retain(|q| q.lease_id != lease_id);
        st.refs.retain(|_, b| b.lease_id != lease_id);
        self.auditor.record(
            AuditEvent::new(
                "COMPUTER_USE.LEASE.REVOKED",
                json!({"lease_id": lease_id, "reason": reason}),
            )
            .tag("threadId", &thread)
            .tag("leaseId", lease_id),
        );
    }

    /// Posts a human signal observed by the Desktop (mouse movement, hotkey, lock…).
    pub fn human_signal(&self, signal: &HumanSignal) -> Value {
        let mut st = lock(&self.state);
        self.poll_human(&mut st);
        self.apply_signal(&mut st, signal, "desktop");
        json!({"applied": true, "paused_leases": st.leases.values().filter(|l| matches!(l.state, LeaseState::Paused { .. })).count(), "queued_held": st.queue.len()})
    }

    // ------------------------------------------------------------------ kill switch

    /// The global `⌘⇧Esc` kill switch.
    pub fn kill_switch(&self, source: &str) -> KillReport {
        let mut st = lock(&self.state);
        self.kill_locked(&mut st, source)
    }

    fn kill_locked(&self, st: &mut State, source: &str) -> KillReport {
        // 1. Revoke every lease (no further dispatch can pass validation).
        let mut revoked = 0;
        for l in st.leases.values_mut() {
            if is_live(&l.state) {
                l.state = LeaseState::Revoked {
                    reason: "kill_switch".to_owned(),
                };
                l.border_visible = false;
                revoked += 1;
            }
        }
        // 2. Flush queued input, refs and pending confirmations.
        let flushed = st.queue.len();
        st.queue.clear();
        st.refs.clear();
        st.confirmations.clear();
        st.frames.clear();
        st.kill_switches += 1;
        // 3. Release synthetic pressed keys / modifiers / buttons.
        let (released, release_error) = match self.backend.release_all() {
            Ok(r) => (r, None),
            Err(e) => (Vec::new(), Some(e.code.to_owned())),
        };
        let report = KillReport {
            source: source
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .take(32)
                .collect(),
            leases_revoked: revoked,
            queued_flushed: flushed,
            released,
            release_error,
        };
        // 4. Audit (queued in the outbox if the sink is down; the revocation already holds).
        self.auditor.record(AuditEvent::new(
            "COMPUTER_USE.KILL_SWITCH.ACTIVATED",
            json!(report),
        ));
        report
    }

    // ------------------------------------------------------------------ leases

    pub fn acquire(&self, thread_id: &str, req: &LeaseRequest) -> Result<SafetyLease> {
        self.guard_replay()?;
        if thread_id.is_empty() {
            return Err(CuError::invalid("thread_id is required"));
        }
        if matches!(req.entry_point, EntryPoint::Terminal | EntryPoint::Script) {
            self.deny(
                thread_id,
                req.window_id,
                codes::ENTRY_POINT_FORBIDDEN,
                "entry_point",
            );
            return Err(CuError::forbidden(
                codes::ENTRY_POINT_FORBIDDEN,
                "terminal and script entry points cannot inherit OS input authority",
            ));
        }
        if !req.approved_by_human {
            self.deny(
                thread_id,
                req.window_id,
                codes::LEASE_REQUIRED,
                "not_approved",
            );
            return Err(CuError::forbidden(
                codes::LEASE_REQUIRED,
                "a computer-use lease is granted by the person for one app window",
            ));
        }
        if req.allowed_actions.is_empty() {
            return Err(CuError::invalid("allowed_actions must not be empty"));
        }
        let ttl = req.ttl_ms.unwrap_or(DEFAULT_LEASE_TTL_MS);
        if ttl == 0 || ttl > MAX_LEASE_TTL_MS {
            return Err(CuError::invalid("ttl_ms must be between 1 ms and 1 hour"));
        }
        if self.mode() == SafetyMode::IsolatedDesktopOnly && !self.backend.isolated() {
            self.deny(
                thread_id,
                req.window_id,
                codes::POLICY_REFUSED,
                "isolated_only",
            );
            return Err(CuError::forbidden(
                codes::POLICY_REFUSED,
                "policy allows GUI control only inside an isolated VM / container desktop",
            ));
        }
        if let Err(reason) = self.backend.availability() {
            return Err(CuError::unavailable(reason));
        }
        if !self.backend.safety_hooks().complete() {
            self.deny(
                thread_id,
                req.window_id,
                codes::SAFETY_HOOKS_MISSING,
                "hooks",
            );
            return Err(err(
                ErrorKind::Unavailable,
                codes::SAFETY_HOOKS_MISSING,
                "this host lacks a reliable kill, pause or capture boundary; control is withheld",
            ));
        }
        let mut st = lock(&self.state);
        if !st.uncertain.is_empty() {
            return Err(err(
                ErrorKind::Conflict,
                codes::UNCERTAIN_EFFECT,
                "a GUI effect from before a crash is uncertain; a person must reconcile it first",
            )
            .with_data(json!({"uncertain": st.uncertain})));
        }
        self.poll_human(&mut st);
        let windows = self.backend.windows()?;
        let Some(window) = windows.iter().find(|w| w.window_id == req.window_id) else {
            self.deny(thread_id, req.window_id, codes::UNLISTED_WINDOW, "unlisted");
            return Err(CuError::forbidden(
                codes::UNLISTED_WINDOW,
                "the window is not listed by the accessibility adapter",
            ));
        };
        if let Some(ex) = classify(window) {
            self.deny(
                thread_id,
                req.window_id,
                codes::EXCLUDED_TARGET,
                ex.as_str(),
            );
            return Err(excluded(ex));
        }
        let lease = SafetyLease {
            lease_id: format!("cl_{}", uuid::Uuid::new_v4().simple()),
            process_instance: window.process.clone(),
            app_id: window.app_id.clone(),
            window_id: window.window_id,
            controller_thread: thread_id.to_owned(),
            allowed_actions: req.allowed_actions.iter().copied().collect(),
            generation: 1,
            expires_at_ms: self.auditor.now_ms().saturating_add(ttl),
            snapshot_generation: 0,
            state: LeaseState::Active,
            border_visible: true,
        };
        // Granting control is an authority change: it must be durable first.
        self.auditor.admit(
            AuditEvent::new(
                "COMPUTER_USE.LEASE.GRANTED",
                json!({
                    "lease_id": lease.lease_id,
                    "window_id": lease.window_id,
                    "app_id": lease.app_id,
                    "process_instance": lease.process_instance,
                    "allowed_actions": lease.allowed_actions,
                    "generation": lease.generation,
                    "ttl_ms": ttl,
                    "mode": self.mode(),
                }),
            )
            .tag("threadId", thread_id)
            .tag("leaseId", &lease.lease_id),
        )?;
        st.leases.insert(lease.lease_id.clone(), lease.clone());
        Ok(lease)
    }

    pub fn lease(&self, lease_id: &str) -> Result<SafetyLease> {
        lock(&self.state)
            .leases
            .get(lease_id)
            .cloned()
            .ok_or_else(|| CuError::not_found("unknown lease"))
    }

    /// Validates a lease for `kind` against its live window. Mutates state on expiry or
    /// target change.
    fn validate(
        &self,
        st: &mut State,
        thread_id: &str,
        lease_id: &str,
        kind: ActionKind,
    ) -> Result<()> {
        let now = self.auditor.now_ms();
        let l = st
            .leases
            .get_mut(lease_id)
            .ok_or_else(|| CuError::forbidden(codes::LEASE_REQUIRED, "unknown lease"))?;
        if l.controller_thread != thread_id {
            return Err(CuError::forbidden(
                codes::NOT_CONTROLLER,
                "this lease belongs to another thread; leases are not inherited",
            ));
        }
        match &l.state {
            LeaseState::Revoked { reason } => {
                return Err(err(
                    ErrorKind::Expired,
                    codes::LEASE_REVOKED,
                    format!("the lease was revoked ({reason})"),
                ))
            }
            LeaseState::Expired => {
                return Err(err(
                    ErrorKind::Expired,
                    codes::LEASE_EXPIRED,
                    "the lease expired",
                ))
            }
            LeaseState::Paused { reason } => {
                return Err(err(
                    ErrorKind::Paused,
                    codes::PAUSED,
                    format!("control is paused ({reason}); a person must resume it"),
                ))
            }
            LeaseState::Active => {}
        }
        if now >= l.expires_at_ms {
            l.state = LeaseState::Expired;
            l.border_visible = false;
            let thread = l.controller_thread.clone();
            self.auditor.record(
                AuditEvent::new("COMPUTER_USE.LEASE.EXPIRED", json!({"lease_id": lease_id}))
                    .tag("threadId", &thread)
                    .tag("leaseId", lease_id),
            );
            st.queue.retain(|q| q.lease_id != lease_id);
            return Err(err(
                ErrorKind::Expired,
                codes::LEASE_EXPIRED,
                "the lease expired",
            ));
        }
        if !l.allowed_actions.contains(&kind) {
            return Err(CuError::forbidden(
                codes::ACTION_NOT_ALLOWED,
                "the lease does not allow this action",
            ));
        }
        self.check_scope(st, lease_id)
    }

    /// Live scope: the leased window is still listed, owned by the same process instance and
    /// not excluded. Revokes the lease otherwise.
    fn check_scope(&self, st: &mut State, lease_id: &str) -> Result<()> {
        let l = st
            .leases
            .get(lease_id)
            .ok_or_else(|| CuError::forbidden(codes::LEASE_REQUIRED, "unknown lease"))?;
        let (window_id, process) = (l.window_id, l.process_instance.clone());
        let windows = self.backend.windows()?;
        let live = windows.iter().find(|w| w.window_id == window_id);
        match live {
            None => {
                self.revoke(st, lease_id, "window_lost");
                Err(CuError::forbidden(
                    codes::UNLISTED_WINDOW,
                    "the leased window is gone",
                ))
            }
            Some(w) if w.process != process => {
                self.revoke(st, lease_id, "process_replaced");
                Err(CuError::forbidden(
                    codes::TARGET_CHANGED,
                    "the window now belongs to a different process instance",
                ))
            }
            Some(w) => match classify(w) {
                Some(ex) => {
                    self.revoke(st, lease_id, ex.as_str());
                    Err(excluded(ex))
                }
                None => Ok(()),
            },
        }
    }

    /// Semantic snapshot of the leased window (`ax-ref` handles; secure fields never get one).
    pub fn snapshot(&self, thread_id: &str, lease_id: &str) -> Result<Value> {
        self.guard_replay()?;
        let mut st = lock(&self.state);
        self.poll_human(&mut st);
        self.validate(&mut st, thread_id, lease_id, ActionKind::Inspect)?;
        let window_id = st.leases[lease_id].window_id;
        let elements = self.backend.ax_tree(window_id)?;
        let l = st
            .leases
            .get_mut(lease_id)
            .expect("invariant: lease validated under same state mutex");
        l.snapshot_generation += 1;
        let generation = l.snapshot_generation;
        let short = lease_id
            .trim_start_matches("cl_")
            .chars()
            .take(8)
            .collect::<String>();
        st.refs.retain(|_, b| b.lease_id != lease_id);
        let mut out = Vec::new();
        for (i, e) in elements.into_iter().enumerate() {
            if e.secure {
                out.push(json!({"role": e.role, "label": e.label, "secure": true, "ref": null}));
                continue;
            }
            let r = format!("ax-ref=l{short}.w{window_id}.g{generation}.e{}", i + 1);
            out.push(json!({
                "ref": r, "role": e.role, "label": e.label, "value": e.value,
                "enabled": e.enabled, "secure": false,
            }));
            st.refs.insert(
                r,
                RefBinding {
                    lease_id: lease_id.to_owned(),
                    window_id,
                    snapshot_generation: generation,
                    element: e,
                },
            );
        }
        Ok(json!({"window_id": window_id, "snapshot_generation": generation, "elements": out}))
    }

    /// A fresh frame of the leased window (vision fallback).
    pub fn capture(&self, thread_id: &str, lease_id: &str) -> Result<WindowFrame> {
        self.guard_replay()?;
        let mut st = lock(&self.state);
        self.poll_human(&mut st);
        self.validate(&mut st, thread_id, lease_id, ActionKind::Capture)?;
        let window_id = st.leases[lease_id].window_id;
        let frame = self.backend.capture(window_id)?;
        if frame.window_id != window_id {
            return Err(CuError::forbidden(
                codes::TARGET_CHANGED,
                "capture returned another window",
            ));
        }
        st.frames.insert(window_id, frame.seq);
        Ok(frame)
    }

    /// A single-use confirmation minted by the person (confirm-each-mutation mode).
    pub fn confirm(&self, lease_id: &str, by_human: bool) -> Result<String> {
        if !by_human {
            return Err(CuError::forbidden(
                codes::CONFIRMATION_REQUIRED,
                "confirmations come from the person",
            ));
        }
        let mut st = lock(&self.state);
        if !st.leases.contains_key(lease_id) {
            return Err(CuError::not_found("unknown lease"));
        }
        let c = format!("cf_{}", uuid::Uuid::new_v4().simple());
        st.confirmations.insert(c.clone());
        Ok(c)
    }

    /// Queues an action (admission happens at dispatch).
    pub fn enqueue(&self, thread_id: &str, req: ActionRequest) -> Result<String> {
        self.guard_replay()?;
        let mut st = lock(&self.state);
        self.poll_human(&mut st);
        if st.queue.len() >= MAX_QUEUE {
            return Err(err(
                ErrorKind::Conflict,
                codes::INVALID,
                "the input queue is full",
            ));
        }
        if !st.leases.contains_key(&req.lease_id) {
            return Err(CuError::forbidden(codes::LEASE_REQUIRED, "unknown lease"));
        }
        let l = &st.leases[&req.lease_id];
        if l.controller_thread != thread_id {
            return Err(CuError::forbidden(
                codes::NOT_CONTROLLER,
                "not this thread's lease",
            ));
        }
        if matches!(l.state, LeaseState::Revoked { .. } | LeaseState::Expired) {
            return Err(err(
                ErrorKind::Expired,
                codes::LEASE_REVOKED,
                "the lease is no longer valid",
            ));
        }
        let generation = l.generation;
        if self.mode() == SafetyMode::ConfirmEachMutation && req.kind.is_mutating() {
            let ok = req
                .confirmation
                .as_ref()
                .is_some_and(|c| st.confirmations.remove(c));
            if !ok {
                return Err(CuError::forbidden(
                    codes::CONFIRMATION_REQUIRED,
                    "policy requires a fresh single-use confirmation for each mutating GUI action",
                ));
            }
        }
        let action_id = format!("ca_{}", uuid::Uuid::new_v4().simple());
        st.queue.push_back(Queued {
            action_id: action_id.clone(),
            thread_id: thread_id.to_owned(),
            lease_id: req.lease_id,
            lease_generation: generation,
            kind: req.kind,
            target: req.target,
            value: req.value,
        });
        Ok(action_id)
    }

    /// Dispatches queued actions in order until the queue is empty or control is paused.
    pub fn drain(&self) -> Vec<ActionOutcome> {
        let mut out = Vec::new();
        let mut st = lock(&self.state);
        loop {
            if self.replay.load(Ordering::SeqCst) {
                break;
            }
            self.poll_human(&mut st);
            let Some(front) = st.queue.front().cloned() else {
                break;
            };
            let paused = st
                .leases
                .get(&front.lease_id)
                .is_some_and(|l| matches!(l.state, LeaseState::Paused { .. }));
            if paused {
                // Held, not dropped: an explicit human resume decides.
                break;
            }
            st.queue.pop_front();
            out.push(self.dispatch(&mut st, front));
        }
        out
    }

    /// Queues and drains one action, returning its outcome.
    pub fn act(&self, thread_id: &str, req: ActionRequest) -> Result<ActionOutcome> {
        let action_id = self.enqueue(thread_id, req)?;
        let outcomes = self.drain();
        if let Some(o) = outcomes.into_iter().find(|o| o.action_id == action_id) {
            return match o.code {
                Some(code) if o.status != "completed" => {
                    Err(err(kind_for(code), code, o.message.unwrap_or_default())
                        .with_data(json!({"action_id": action_id})))
                }
                _ => Ok(o),
            };
        }
        let held = lock(&self.state)
            .queue
            .iter()
            .any(|q| q.action_id == action_id);
        if held {
            Err(err(
                ErrorKind::Paused,
                codes::PAUSED,
                "control paused for the human; the action is held until an explicit resume",
            )
            .with_data(json!({"action_id": action_id, "held": true})))
        } else {
            Err(err(
                ErrorKind::Expired,
                codes::LEASE_REVOKED,
                "the action was flushed before dispatch",
            )
            .with_data(json!({"action_id": action_id})))
        }
    }

    fn refuse(&self, q: &Queued, e: &CuError, admitted: bool) -> ActionOutcome {
        self.auditor.record(
            AuditEvent::new(
                "COMPUTER_USE.ACTION.DENIED",
                json!({"action_id": q.action_id, "lease_id": q.lease_id, "kind": q.kind,
                       "code": e.code, "after_admission": admitted}),
            )
            .tag("threadId", &q.thread_id)
            .tag("leaseId", &q.lease_id),
        );
        ActionOutcome {
            action_id: q.action_id.clone(),
            status: "denied",
            code: Some(e.code),
            message: Some(e.message.clone()),
        }
    }

    fn dispatch(&self, st: &mut State, q: Queued) -> ActionOutcome {
        match self.prepare(st, &q) {
            Ok((window_id, plan)) => self.admit_and_dispatch(st, q, window_id, plan),
            Err(e) => self.refuse(&q, &e, false),
        }
    }

    /// All pre-admission checks; returns the concrete effect.
    fn prepare(&self, st: &mut State, q: &Queued) -> Result<(u64, Effect)> {
        self.validate(st, &q.thread_id, &q.lease_id, q.kind)?;
        let l = &st.leases[&q.lease_id];
        if l.generation != q.lease_generation {
            return Err(CuError::expired(
                codes::STALE_REF,
                "the lease scope was revalidated after this action was queued",
            ));
        }
        let window_id = l.window_id;
        let snapshot_generation = l.snapshot_generation;
        // Focus race: input goes only to the focused leased window.
        if self.backend.focused_window()? != Some(window_id) {
            return Err(CuError::forbidden(
                codes::FOCUS_RACE,
                "the leased window is not focused; refusing to send input elsewhere",
            ));
        }
        let effect = match (&q.target, q.kind) {
            (ActionTarget::Ref { r#ref }, kind) => {
                let b = st.refs.get(r#ref).ok_or_else(|| {
                    CuError::expired(
                        codes::STALE_REF,
                        "unknown or expired ax-ref; take a new snapshot",
                    )
                })?;
                if b.lease_id != q.lease_id
                    || b.window_id != window_id
                    || b.snapshot_generation != snapshot_generation
                {
                    return Err(CuError::expired(
                        codes::STALE_REF,
                        "the ax-ref is bound to another session, window or snapshot generation",
                    ));
                }
                if b.element.secure {
                    return Err(CuError::forbidden(
                        codes::SECURE_FIELD,
                        "secure fields are never driven",
                    ));
                }
                let (cx, cy) = b.element.bounds.center();
                self.check_hit(window_id, cx, cy, Some(&b.element.element_id))?;
                match kind {
                    ActionKind::Press => {
                        Effect::Perform(b.element.element_id.clone(), AxAction::Press)
                    }
                    ActionKind::SetValue => Effect::Perform(
                        b.element.element_id.clone(),
                        AxAction::SetValue(
                            q.value
                                .clone()
                                .ok_or_else(|| CuError::invalid("value is required"))?,
                        ),
                    ),
                    ActionKind::Pointer => Effect::Inject(InputEvent::Click { x: cx, y: cy }),
                    ActionKind::Scroll => Effect::Inject(InputEvent::Scroll {
                        dx: 0,
                        dy: scroll_amount(q.value.as_deref()),
                    }),
                    _ => {
                        return Err(CuError::invalid(
                            "this action does not take an element target",
                        ))
                    }
                }
            }
            (ActionTarget::Pixel { x, y, frame_seq }, ActionKind::Pointer | ActionKind::Scroll) => {
                if st.frames.get(&window_id) != Some(frame_seq) {
                    return Err(CuError::expired(
                        codes::STALE_REF,
                        "pixel input needs the latest approved-window frame; capture again",
                    ));
                }
                let hit = self.check_hit(window_id, *x, *y, None)?;
                if let Some(eid) = hit {
                    if self
                        .backend
                        .ax_tree(window_id)?
                        .iter()
                        .any(|e| e.element_id == eid && e.secure)
                    {
                        return Err(CuError::forbidden(
                            codes::SECURE_FIELD,
                            "the point is over a secure field",
                        ));
                    }
                }
                if q.kind == ActionKind::Pointer {
                    Effect::Inject(InputEvent::Click { x: *x, y: *y })
                } else {
                    Effect::Inject(InputEvent::Scroll {
                        dx: 0,
                        dy: scroll_amount(q.value.as_deref()),
                    })
                }
            }
            (ActionTarget::Focused {}, ActionKind::Key) => {
                let combo = q
                    .value
                    .clone()
                    .ok_or_else(|| CuError::invalid("value is required"))?;
                let mut parts: Vec<String> = combo
                    .split('+')
                    .map(|p| p.trim().to_ascii_lowercase())
                    .collect();
                let key = parts
                    .pop()
                    .filter(|k| !k.is_empty())
                    .ok_or_else(|| CuError::invalid("empty key"))?;
                Effect::Inject(InputEvent::Key {
                    key,
                    modifiers: parts,
                })
            }
            _ => return Err(CuError::invalid("unsupported target / action combination")),
        };
        // Secure input may have started since validation.
        if self
            .backend
            .windows()?
            .iter()
            .any(|w| w.window_id == window_id && w.secure_input_active)
        {
            return Err(excluded(Exclusion::SecureInput));
        }
        Ok((window_id, effect))
    }

    fn check_hit(
        &self,
        window_id: u64,
        x: i32,
        y: i32,
        element: Option<&str>,
    ) -> Result<Option<String>> {
        let hit = self.backend.hit_test(window_id, x, y)?;
        if hit.window_id != window_id || hit.occluded {
            return Err(CuError::forbidden(
                codes::OVERLAY,
                "another window or overlay covers the target; refusing",
            ));
        }
        if let (Some(want), Some(got)) = (element, hit.element_id.as_deref()) {
            if want != got {
                return Err(CuError::forbidden(
                    codes::OVERLAY,
                    "the hit test found a different element",
                ));
            }
        }
        Ok(hit.element_id)
    }

    fn admit_and_dispatch(
        &self,
        st: &mut State,
        q: Queued,
        window_id: u64,
        effect: Effect,
    ) -> ActionOutcome {
        let admitted = AuditEvent::new(
            "COMPUTER_USE.ACTION.ADMITTED",
            json!({
                "action_id": q.action_id,
                "lease_id": q.lease_id,
                "window_id": window_id,
                "kind": q.kind,
                "lease_generation": q.lease_generation,
                "target": match &q.target { ActionTarget::Ref { .. } => "ax_ref", ActionTarget::Pixel { .. } => "pixel", ActionTarget::Focused {} => "focused" },
                // Values are never audited, only their length.
                "value_len": q.value.as_ref().map(|v| v.chars().count()),
            }),
        )
        .tag("threadId", &q.thread_id)
        .tag("leaseId", &q.lease_id);
        if let Err(e) = self.auditor.admit(admitted) {
            return ActionOutcome {
                action_id: q.action_id,
                status: "refused",
                code: Some(e.code),
                message: Some(e.message),
            };
        }
        // Recheck live policy and lease generation immediately at dispatch.
        self.poll_human(st);
        let still_ok =
            st.leases.get(&q.lease_id).is_some_and(|l| {
                l.state == LeaseState::Active && l.generation == q.lease_generation
            }) && !self.replay.load(Ordering::SeqCst);
        if !still_ok {
            let e = err(
                ErrorKind::Paused,
                codes::PAUSED,
                "control changed between admission and dispatch",
            );
            // Requeue if merely paused (held for resume); otherwise it is denied.
            let paused = st
                .leases
                .get(&q.lease_id)
                .is_some_and(|l| matches!(l.state, LeaseState::Paused { .. }));
            let outcome = self.refuse(&q, &e, true);
            if paused {
                // A denied admission is settled; the held copy needs a fresh admission later.
                let mut held = q;
                held.action_id = format!("ca_{}", uuid::Uuid::new_v4().simple());
                st.queue.push_front(held);
            }
            return outcome;
        }
        let result = match &effect {
            Effect::Perform(element, action) => self.backend.perform(window_id, element, action),
            Effect::Inject(event) => self.backend.inject(window_id, event),
        };
        let (ty, status, code, message) = match &result {
            Ok(()) => ("COMPUTER_USE.ACTION.COMPLETED", "completed", None, None),
            Err(e) => (
                "COMPUTER_USE.ACTION.FAILED",
                "failed",
                Some(e.code),
                Some(e.message.clone()),
            ),
        };
        self.auditor.record(
            AuditEvent::new(
                ty,
                json!({"action_id": q.action_id, "lease_id": q.lease_id, "code": code}),
            )
            .tag("threadId", &q.thread_id)
            .tag("leaseId", &q.lease_id),
        );
        ActionOutcome {
            action_id: q.action_id,
            status,
            code,
            message,
        }
    }

    /// Explicit human resume after scope revalidation. Expires older refs and queued actions.
    pub fn resume(&self, thread_id: &str, lease_id: &str, by_human: bool) -> Result<Value> {
        self.guard_replay()?;
        if !by_human {
            return Err(CuError::forbidden(
                codes::PAUSED,
                "only the person can resume control",
            ));
        }
        let mut st = lock(&self.state);
        self.poll_human(&mut st);
        let l = st
            .leases
            .get_mut(lease_id)
            .ok_or_else(|| CuError::not_found("unknown lease"))?;
        if l.controller_thread != thread_id {
            return Err(CuError::forbidden(
                codes::NOT_CONTROLLER,
                "not this thread's lease",
            ));
        }
        if !matches!(l.state, LeaseState::Paused { .. }) {
            return Err(CuError::invalid("the lease is not paused"));
        }
        if self.auditor.now_ms() >= l.expires_at_ms {
            l.state = LeaseState::Expired;
            l.border_visible = false;
            return Err(err(
                ErrorKind::Expired,
                codes::LEASE_EXPIRED,
                "the lease expired while paused",
            ));
        }
        // Revalidate scope: window listed, same process instance, not excluded.
        self.check_scope(&mut st, lease_id)?;
        let l = st
            .leases
            .get_mut(lease_id)
            .expect("invariant: lease validated under same state mutex");
        l.state = LeaseState::Active;
        l.generation += 1;
        l.snapshot_generation += 1;
        l.border_visible = true;
        let generation = l.generation;
        let before = st.queue.len();
        st.queue
            .retain(|q| q.lease_id != lease_id || q.lease_generation == generation);
        let dropped = before - st.queue.len();
        st.refs.retain(|_, b| b.lease_id != lease_id);
        self.auditor.record(
            AuditEvent::new(
                "COMPUTER_USE.LEASE.RESUMED",
                json!({"lease_id": lease_id, "generation": generation, "stale_actions_dropped": dropped}),
            )
            .tag("threadId", thread_id)
            .tag("leaseId", lease_id),
        );
        Ok(
            json!({"lease_id": lease_id, "state": "active", "generation": generation, "stale_actions_dropped": dropped}),
        )
    }

    /// Voluntary release by the controller.
    pub fn release(&self, thread_id: &str, lease_id: &str) -> Result<bool> {
        let mut st = lock(&self.state);
        let l = st
            .leases
            .get(lease_id)
            .ok_or_else(|| CuError::not_found("unknown lease"))?;
        if l.controller_thread != thread_id {
            return Err(CuError::forbidden(
                codes::NOT_CONTROLLER,
                "not this thread's lease",
            ));
        }
        self.revoke(&mut st, lease_id, "released");
        Ok(true)
    }

    /// Expires leases past their monotonic deadline.
    pub fn sweep(&self) -> usize {
        let now = self.auditor.now_ms();
        let mut st = lock(&self.state);
        let expired: Vec<(String, String)> = st
            .leases
            .values_mut()
            .filter(|l| is_live(&l.state) && now >= l.expires_at_ms)
            .map(|l| {
                l.state = LeaseState::Expired;
                l.border_visible = false;
                (l.lease_id.clone(), l.controller_thread.clone())
            })
            .collect();
        for (id, thread) in &expired {
            st.queue.retain(|q| q.lease_id != *id);
            st.refs.retain(|_, b| b.lease_id != *id);
            self.auditor.record(
                AuditEvent::new("COMPUTER_USE.LEASE.EXPIRED", json!({"lease_id": id}))
                    .tag("threadId", thread)
                    .tag("leaseId", id),
            );
        }
        // Forget long-dead leases so memory stays bounded.
        st.leases.retain(|_, l| {
            is_live(&l.state) || now < l.expires_at_ms.saturating_add(MAX_LEASE_TTL_MS)
        });
        expired.len()
    }

    /// Live leases past their deadline that a sweep would expire.
    pub fn expired_pending(&self) -> usize {
        let now = self.auditor.now_ms();
        lock(&self.state)
            .leases
            .values()
            .filter(|l| is_live(&l.state) && now >= l.expires_at_ms)
            .count()
    }
}

#[derive(Debug, Clone)]
enum Effect {
    Perform(String, AxAction),
    Inject(InputEvent),
}

fn is_live(s: &LeaseState) -> bool {
    matches!(s, LeaseState::Active | LeaseState::Paused { .. })
}

fn scroll_amount(v: Option<&str>) -> i32 {
    v.and_then(|s| s.parse().ok()).unwrap_or(-3).clamp(-50, 50)
}

fn excluded(ex: Exclusion) -> CuError {
    CuError::forbidden(
        codes::EXCLUDED_TARGET,
        format!(
            "hard exclusion: {} windows are never acquired or driven",
            ex.as_str()
        ),
    )
    .with_data(json!({"exclusion": ex}))
}

fn kind_for(code: &str) -> ErrorKind {
    match code {
        codes::PAUSED => ErrorKind::Paused,
        codes::STALE_REF | codes::LEASE_EXPIRED | codes::LEASE_REVOKED => ErrorKind::Expired,
        codes::AUDIT_FAILED => ErrorKind::Unavailable,
        codes::INVALID => ErrorKind::Invalid,
        _ => ErrorKind::Forbidden,
    }
}

#[cfg(test)]
mod scope_tests;
