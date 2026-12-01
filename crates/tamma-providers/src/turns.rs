//! The per-daemon live turn registry (Wave 13D).
//!
//! `provider.turn.start` hands a [`TurnStartSpec`] to [`ActiveTurnRegistry::start`], which runs
//! the hub's streaming turn pipeline ([`ProviderHub::run_turn_streaming`]) on a worker thread and
//! returns a `turn_id` immediately. While it runs:
//!
//! * every [`TurnEvent`] is buffered with a monotonic `seq` (bounded; the oldest are dropped
//!   and reported as a gap) so `provider.turn.events` can page it with a cursor and an optional
//!   long-poll — the reliable path for both CLI and Desktop over plain JSON-RPC;
//! * an optional per-start [`TurnNotifier`] pushes each event live (the daemon uses it for
//!   `provider.turn.event` notifications on the starting connection);
//! * lifecycle events (not text / thinking deltas, which are ephemeral) are appended to the DCB
//!   store as `PROVIDER_RUN.TURN.STREAMED`;
//! * `steer` feeds the turn's steering channel (also used to answer structured questions);
//! * `cancel` triggers [`TurnControl::cancel`];
//! * `respond` resolves a pending [`ApprovalRequest`] by `request_id`. Approvals **fail closed**:
//!   no answer within the bound, cancellation, or the turn ending all deny.

use std::collections::{HashMap, VecDeque};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::approvals::{ApprovalHint, ApprovalReview, Disposition};
use tamma_decide::DecisionEngine;

use crate::driver::{
    ApprovalDecision, ApprovalHandler, ApprovalRequest, TurnControl, TurnEvent, TurnEventSink,
    TurnExecutionContext,
};
use crate::error::HubError;
use crate::events::{self as ev, EventSink, ProviderEvent};
use crate::hub::{ProviderHub, TurnSpec};

/// Events buffered per turn before the oldest are dropped.
pub const MAX_BUFFERED_EVENTS: usize = 10_000;
/// Concurrently running streaming turns per daemon.
pub const MAX_RUNNING_TURNS: usize = 16;
/// Finished turns kept for late `events` / `status` reads.
const MAX_FINISHED_TURNS: usize = 64;
/// Longest `provider.turn.events` long-poll.
pub const MAX_EVENTS_WAIT: Duration = Duration::from_secs(30);
/// Largest page.
pub const MAX_EVENTS_PAGE: usize = 1_000;
/// Default bound on a pending interactive approval.
pub const DEFAULT_INTERACTIVE_APPROVAL_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Longest steering message.
pub const MAX_STEER_BYTES: usize = 64 * 1024;
const APPROVAL_POLL: Duration = Duration::from_millis(25);

/// `provider.turn.start` params: [`TurnSpec`] plus interactive options.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnStartSpec {
    pub workflow_id: String,
    pub input: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub task_type: Option<String>,
    #[serde(default)]
    pub phase: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub estimated_input_tokens: Option<u64>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub checkpoint_id: Option<String>,
    /// Route tool approvals to `provider.turn.approval.respond` (default). `false` denies every
    /// tool request without asking.
    #[serde(default = "yes")]
    pub interactive: bool,
    /// Bound on each pending approval (1 s – 1 h; default 5 min). Unanswered → deny.
    #[serde(default)]
    pub approval_timeout_ms: Option<u64>,
    /// Tool allowlist (`[]` = no tools); see [`TurnSpec::allowed_tools`].
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
    /// Hard model-turn budget; see [`TurnSpec::max_turns`].
    #[serde(default)]
    pub max_turns: Option<u16>,
}

fn yes() -> bool {
    true
}

impl TurnStartSpec {
    fn turn_spec(&self) -> TurnSpec {
        TurnSpec {
            required_session: None,
            approval_policy: Default::default(),
            cwd: None,
            workflow_id: self.workflow_id.clone(),
            input: self.input.clone(),
            project_id: self.project_id.clone(),
            role: self.role.clone(),
            task_type: self.task_type.clone(),
            phase: self.phase.clone(),
            task: self.task.clone(),
            estimated_input_tokens: self.estimated_input_tokens,
            max_output_tokens: self.max_output_tokens,
            checkpoint_id: self.checkpoint_id.clone(),
            review_authors: Vec::new(),
            ephemeral: false,
            mcp_servers: Vec::new(),
            allowed_tools: self.allowed_tools.clone(),
            max_turns: self.max_turns,
        }
    }

    fn approval_timeout(&self) -> Duration {
        self.approval_timeout_ms
            .map(|ms| Duration::from_millis(ms.clamp(1_000, 3_600_000)))
            .unwrap_or(DEFAULT_INTERACTIVE_APPROVAL_TIMEOUT)
    }
}

/// `allow_once` | `allow_session` | `deny`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalChoice {
    AllowOnce,
    AllowSession,
    Deny,
}

impl ApprovalChoice {
    fn decision(self, reason: Option<&str>) -> ApprovalDecision {
        match self {
            ApprovalChoice::AllowOnce => ApprovalDecision::AllowOnce,
            ApprovalChoice::AllowSession => ApprovalDecision::AllowSession,
            ApprovalChoice::Deny => ApprovalDecision::deny(
                reason
                    .map(|r| tamma_core::redact::sanitize(r, 512))
                    .unwrap_or_else(|| "denied by the operator".into()),
            ),
        }
    }
}

/// Lifecycle of a live turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveTurnStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

/// One buffered event.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BufferedEvent {
    pub seq: u64,
    pub at_ms: i64,
    pub event: Value,
}

/// Pushes one event of a turn live (e.g. a JSON-RPC notification). Must not block.
pub type TurnNotifier = Arc<dyn Fn(&str, &BufferedEvent) + Send + Sync>;

#[derive(Debug, Clone, Serialize)]
struct PendingApproval {
    request: ApprovalRequest,
    requested_at_ms: i64,
    expires_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<ApprovalHint>,
}

struct Steer {
    id: String,
    text: String,
    ack: mpsc::Sender<()>,
}

struct ReviewSlot {
    fingerprint: [u8; 32],
    review: Arc<OnceLock<ApprovalReview>>,
    published: bool,
    consumed: bool,
}

struct TurnState {
    reviews: HashMap<String, ReviewSlot>,
    status: LiveTurnStatus,
    events: VecDeque<BufferedEvent>,
    next_seq: u64,
    dropped: u64,
    pending: HashMap<String, (PendingApproval, mpsc::Sender<ApprovalDecision>)>,
    /// Receivers of approvals announced (and answerable) before the driver blocks on them.
    parked: HashMap<String, mpsc::Receiver<ApprovalDecision>>,
    consumed_steers: Vec<String>,
    steer: Option<mpsc::Sender<Steer>>,
    result: Option<Value>,
    finished_at_ms: Option<i64>,
}

struct LiveTurn {
    decisions: Arc<dyn DecisionEngine>,
    cwd: Option<std::path::PathBuf>,
    policy: crate::approvals::ReadPolicy,
    project_id: Option<String>,
    sub_thread_id: Option<String>,
    turn_id: String,
    workflow_id: String,
    started_at_ms: i64,
    control: TurnControl,
    state: Mutex<TurnState>,
    changed: Condvar,
    /// Dropped once the turn finishes, releasing whatever the notifier holds (e.g. the
    /// starting connection's outbound queue).
    notify: Mutex<Option<TurnNotifier>>,
    store: EventSink,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn kind_of(event: &Value) -> &str {
    event.get("type").and_then(Value::as_str).unwrap_or("")
}

impl LiveTurn {
    fn lock(&self) -> MutexGuard<'_, TurnState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The event sink and handler may arrive in either order. Evaluate once outside the
    /// registry lock. Recheck local policy before dispatch in case a path has changed.
    fn approval(
        &self,
        req: &ApprovalRequest,
        timeout: Option<Duration>,
        consume: bool,
    ) -> Disposition {
        // Remember identity without retaining a second copy of potentially large tool input.
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        if serde_json::to_writer(&mut digest, req).is_err() {
            return Disposition::Refuse;
        }
        let fingerprint: [u8; 32] = digest.finalize().into();
        let entry = {
            let mut state = self.lock();
            if state.status != LiveTurnStatus::Running || self.control.is_cancelled() {
                return Disposition::Refuse;
            }
            let slot = state
                .reviews
                .entry(req.request_id.clone())
                .or_insert_with(|| ReviewSlot {
                    fingerprint,
                    review: Arc::default(),
                    published: false,
                    consumed: false,
                });
            if slot.fingerprint != fingerprint || (consume && slot.consumed) {
                return Disposition::Refuse;
            }
            slot.consumed |= consume;
            slot.review.clone()
        };
        let baseline = if timeout.is_none() {
            Disposition::Refuse
        } else if self.policy.allows(self.cwd.as_deref(), req) {
            Disposition::Run
        } else {
            Disposition::Ask
        };
        let review = entry.get_or_init(|| {
            let project_id = self.project_id.as_deref().unwrap_or("default");
            let mut decision_req = self.policy.classify_decision(
                project_id,
                &self.workflow_id,
                self.cwd.as_deref(),
                req,
            );
            if timeout.is_none() {
                decision_req.action.primary.out_of_scope = true;
                decision_req.action.primary.force_reason =
                    Some("non-interactive turn denies tool requests".into());
            }
            let (_, audit) = tamma_decide::decision::DecisionModule::with_rules(self.policy.dial)
                .decide_with_audit(&decision_req);
            (self.store)(
                ProviderEvent::new(
                    tamma_decide::decision::DECISION_MADE_EVENT_TYPE,
                    audit.to_payload(),
                )
                .tag(ev::TAG_PROJECT, project_id)
                .tag(ev::TAG_WORKFLOW, &self.workflow_id)
                .tag("decisionId", &audit.audit_id),
            );
            ApprovalReview::evaluate(
                self.decisions.as_ref(),
                &self.turn_id,
                req,
                baseline,
                self.policy.dial,
            )
        });
        let disposition = if review.disposition == Disposition::Run {
            baseline
        } else {
            review.disposition
        };
        let mut state = self.lock();
        if state.status != LiveTurnStatus::Running || self.control.is_cancelled() {
            return Disposition::Refuse;
        }
        if disposition == Disposition::Run {
            return disposition;
        }
        let Some(slot) = state.reviews.get_mut(&req.request_id) else {
            return Disposition::Refuse;
        };
        if slot.published {
            return disposition;
        }
        slot.published = true;
        if let Some(timeout) = timeout.filter(|_| disposition == Disposition::Ask) {
            let (tx, rx) = mpsc::channel();
            let now = now_ms();
            state.pending.insert(
                req.request_id.clone(),
                (
                    PendingApproval {
                        request: req.clone(),
                        requested_at_ms: now,
                        expires_at_ms: now
                            .saturating_add(i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX)),
                        hint: review.hint,
                    },
                    tx,
                ),
            );
            state.parked.insert(req.request_id.clone(), rx);
        }
        drop(state);
        if let Ok(mut event) = serde_json::to_value(TurnEvent::ApprovalRequested(req.clone())) {
            if let Some(hint) = review.hint {
                event["hint"] = json!(hint);
            }
            self.push(event);
        }
        disposition
    }

    /// Buffers, stores and pushes one event.
    fn push(&self, event: Value) {
        let buffered = {
            let mut st = self.lock();
            let b = BufferedEvent {
                seq: st.next_seq,
                at_ms: now_ms(),
                event,
            };
            st.next_seq += 1;
            st.events.push_back(b.clone());
            while st.events.len() > MAX_BUFFERED_EVENTS {
                st.events.pop_front();
                st.dropped += 1;
            }
            b
        };
        self.changed.notify_all();
        let kind = kind_of(&buffered.event);
        if !matches!(kind, "text_delta" | "thinking_delta") {
            (self.store)(
                ProviderEvent::new(
                    ev::TURN_STREAMED,
                    json!({
                        "turnId": self.turn_id, "workflowId": self.workflow_id,
                        "seq": buffered.seq, "event": stored_view(&buffered.event),
                    }),
                )
                .tag(ev::TAG_WORKFLOW, self.workflow_id.clone()),
            );
        }
        let notify = self
            .notify
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(n) = notify {
            n(&self.turn_id, &buffered);
        }
    }
}

/// The durable copy of an event: bounded, with tool inputs / outputs reduced to their size.
fn stored_view(event: &Value) -> Value {
    let mut v = event.clone();
    if let Some(o) = v.as_object_mut() {
        for field in ["input", "output", "questions", "suggestions"] {
            if let Some(x) = o.get(field) {
                let bytes = x.to_string().len();
                o.insert(field.into(), json!({"bytes": bytes}));
            }
        }
        if let Some(Value::Object(outcome)) = o.get_mut("outcome") {
            if let Some(out) = outcome.get("output") {
                let bytes = out.to_string().len();
                outcome.insert("output".into(), json!({"bytes": bytes}));
            }
        }
    }
    v
}

/// Streams driver events into the live turn.
struct RegistrySink {
    turn: Arc<LiveTurn>,
    /// `Some` for interactive turns: announced approvals become answerable immediately.
    approval_timeout: Option<Duration>,
}

impl TurnEventSink for RegistrySink {
    fn on_event(&self, event: TurnEvent) {
        if let TurnEvent::ApprovalRequested(req) = &event {
            self.turn.approval(req, self.approval_timeout, false);
            return;
        }
        if let Ok(v) = serde_json::to_value(&event) {
            self.turn.push(v);
        }
    }
}

/// Parks each approval until `respond`, the bound, cancellation or the turn's end.
struct RegistryApprovals {
    turn: Arc<LiveTurn>,
    timeout: Duration,
}

impl ApprovalHandler for RegistryApprovals {
    fn decide(&self, req: &ApprovalRequest) -> ApprovalDecision {
        match self.turn.approval(req, Some(self.timeout), true) {
            Disposition::Run => return ApprovalDecision::AllowOnce,
            Disposition::Refuse => {
                return ApprovalDecision::deny("the request is no longer available")
            }
            Disposition::Ask => {}
        }
        let rx = self.turn.lock().parked.remove(&req.request_id);
        self.turn.changed.notify_all();
        let Some(rx) = rx else {
            // The turn already finished (or the slot was consumed): fail closed.
            return ApprovalDecision::deny("the turn is no longer running");
        };
        let deadline = Instant::now() + self.timeout;
        let (decision, cause) = loop {
            match rx.recv_timeout(APPROVAL_POLL) {
                Ok(d) => break (d, "operator"),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break (
                        ApprovalDecision::deny("the approval channel closed"),
                        "disconnected",
                    )
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if self.turn.control.is_cancelled() {
                break (
                    ApprovalDecision::deny("the turn was cancelled"),
                    "cancelled",
                );
            }
            if Instant::now() >= deadline {
                break (ApprovalDecision::deny("approval timed out"), "timeout");
            }
        };
        let removed = self.turn.lock().pending.remove(&req.request_id).is_some();
        // An operator answer already recorded its own resolution event in `respond`.
        if removed || cause != "operator" {
            self.turn.push(json!({
                "type": "approval_resolved", "request_id": req.request_id,
                "decision": decision, "cause": cause,
            }));
        }
        decision
    }
}

/// The per-daemon registry of live streaming turns.
pub struct ActiveTurnRegistry {
    // One control spans the short gaps between turns of an in-progress workflow drive.
    drives: Mutex<HashMap<String, TurnControl>>,
    turns: Mutex<HashMap<String, Arc<LiveTurn>>>,
    store: EventSink,
}

impl std::fmt::Debug for ActiveTurnRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveTurnRegistry")
            .field("turns", &self.lock().len())
            .finish_non_exhaustive()
    }
}

impl ActiveTurnRegistry {
    /// `store` receives the durable `PROVIDER_RUN.TURN.STREAMED` lifecycle events.
    pub fn new(store: EventSink) -> Self {
        ActiveTurnRegistry {
            drives: Mutex::new(HashMap::new()),
            turns: Mutex::new(HashMap::new()),
            store,
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<LiveTurn>>> {
        self.turns.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn get(&self, turn_id: &str) -> Result<Arc<LiveTurn>, HubError> {
        self.lock()
            .get(turn_id)
            .cloned()
            .ok_or_else(|| HubError::not_found(format!("unknown turn `{turn_id}`")))
    }

    fn prune(map: &mut HashMap<String, Arc<LiveTurn>>) {
        let mut finished: Vec<(i64, String)> = map
            .values()
            .filter_map(|t| t.lock().finished_at_ms.map(|f| (f, t.turn_id.clone())))
            .collect();
        if finished.len() > MAX_FINISHED_TURNS {
            finished.sort();
            let excess = finished.len() - MAX_FINISHED_TURNS;
            for (_, id) in finished.into_iter().take(excess) {
                map.remove(&id);
            }
        }
    }

    /// Starts a streaming turn on a worker thread and returns its id immediately.
    pub fn start(
        &self,
        hub: Arc<ProviderHub>,
        spec: TurnStartSpec,
        notify: Option<TurnNotifier>,
    ) -> Result<Value, HubError> {
        let timeout = spec.approval_timeout();
        let interactive = spec.interactive;
        let spec = spec.turn_spec();
        let (turn, exec) = self.register(
            hub.decisions.clone(),
            &spec,
            None,
            interactive,
            timeout,
            None,
            notify,
        )?;
        let worker = turn.clone();
        let spawned = std::thread::Builder::new()
            .name("tamma-provider-turn".into())
            .spawn(move || {
                let result = hub.run_turn_streaming(spec, &exec);
                drop(exec);
                Self::finish(&worker, &result);
            });
        if spawned.is_err() {
            Self::finish(
                &turn,
                &Err(HubError::internal("cannot start the turn worker")),
            );
        }
        Ok(json!({
            "turn_id": turn.turn_id,
            "workflow_id": turn.workflow_id,
            "status": LiveTurnStatus::Running,
            "started_at_ms": turn.started_at_ms,
        }))
    }

    /// Run an existing chat or agent request with answerable approvals, preserving its route and tools.
    pub fn run_owned(
        &self,
        hub: &ProviderHub,
        spec: TurnSpec,
        sub_thread_id: Option<&str>,
        thread_execution: Option<Arc<TurnExecutionContext>>,
    ) -> Result<Value, HubError> {
        let (turn, exec) = self.register(
            hub.decisions.clone(),
            &spec,
            sub_thread_id,
            true,
            DEFAULT_INTERACTIVE_APPROVAL_TIMEOUT,
            thread_execution,
            None,
        )?;
        let result = hub.run_turn_streaming(spec, &exec);
        Self::finish(&turn, &result);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn register(
        &self,
        decisions: Arc<dyn DecisionEngine>,
        spec: &TurnSpec,
        sub_thread_id: Option<&str>,
        interactive: bool,
        timeout: Duration,
        thread_execution: Option<Arc<TurnExecutionContext>>,
        notify: Option<TurnNotifier>,
    ) -> Result<(Arc<LiveTurn>, TurnExecutionContext), HubError> {
        if spec.workflow_id.is_empty() || spec.workflow_id.len() > 128 {
            return Err(HubError::invalid("workflow_id must be 1-128 bytes"));
        }
        let mut map = self.lock();
        Self::prune(&mut map);
        let running: Vec<&Arc<LiveTurn>> = map
            .values()
            .filter(|t| t.lock().status == LiveTurnStatus::Running)
            .collect();
        if running.iter().any(|t| t.workflow_id == spec.workflow_id) {
            return Err(HubError::conflict(format!(
                "workflow `{}` already has a live turn",
                spec.workflow_id
            )));
        }
        if running.len() >= MAX_RUNNING_TURNS {
            return Err(HubError::new(
                tamma_core::ErrorCode::Overloaded,
                "too many live provider turns",
            ));
        }
        let control = thread_execution
            .as_ref()
            .map(|e| e.cancel.clone())
            .or_else(|| {
                self.drives
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&spec.workflow_id)
                    .cloned()
            })
            .unwrap_or_default();
        let turn_id = uuid::Uuid::now_v7().to_string();

        let turn = Arc::new(LiveTurn {
            decisions,
            cwd: spec.cwd.clone(),
            policy: spec.approval_policy.clone(),
            turn_id: turn_id.clone(),
            workflow_id: spec.workflow_id.clone(),
            project_id: spec.project_id.clone(),
            sub_thread_id: sub_thread_id.map(str::to_owned),
            started_at_ms: now_ms(),
            control: control.clone(),
            state: Mutex::new(TurnState {
                reviews: HashMap::new(),
                status: LiveTurnStatus::Running,
                events: VecDeque::new(),
                next_seq: 1,
                dropped: 0,
                pending: HashMap::new(),
                parked: HashMap::new(),
                consumed_steers: Vec::new(),
                steer: None,
                result: None,
                finished_at_ms: None,
            }),
            changed: Condvar::new(),
            notify: Mutex::new(notify),
            store: self.store.clone(),
        });
        let sink = RegistrySink {
            turn: turn.clone(),
            approval_timeout: interactive.then_some(timeout),
        };
        let mut exec = TurnExecutionContext::new(Arc::new(sink))
            .with_control(control)
            // The registry's own bound fires first so the resolution is recorded.
            .with_approval_timeout(timeout + Duration::from_secs(2));
        if interactive {
            exec = exec.with_approvals(Arc::new(RegistryApprovals {
                turn: turn.clone(),
                timeout,
            }));
        }
        if let Some(existing) = thread_execution {
            // Delegations accept input through the durable thread.send queue only.
            exec = exec.with_durable_steers(move || existing.try_steer());
        } else {
            let (send, recv) = mpsc::channel::<Steer>();
            turn.lock().steer = Some(send);
            let recv = Mutex::new(recv);
            let recipient = turn.clone();
            exec = exec.with_durable_steers(move || {
                let steer = recv.lock().ok()?.try_recv().ok()?;
                recipient.lock().consumed_steers.push(steer.id.clone());
                recipient.push(json!({"type":"steer_delivered","message_id":steer.id}));
                let _ = steer.ack.send(());
                Some(steer.text)
            });
        }
        map.insert(turn_id.clone(), turn.clone());
        drop(map);
        turn.push(json!({
            "type": "turn_started", "turn_id": turn_id, "workflow_id": spec.workflow_id,
            "interactive": interactive,
            "approval_timeout_ms": u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        }));
        Ok((turn, exec))
    }

    fn finish(turn: &Arc<LiveTurn>, result: &Result<Value, HubError>) {
        let (status, payload) = match result {
            Ok(v) => {
                let s = match v.get("status").and_then(Value::as_str) {
                    Some("completed") => LiveTurnStatus::Completed,
                    Some("cancelled") => LiveTurnStatus::Cancelled,
                    _ if turn.control.is_cancelled() => LiveTurnStatus::Cancelled,
                    _ => LiveTurnStatus::Failed,
                };
                (s, v.clone())
            }
            Err(e) => (
                if turn.control.is_cancelled() {
                    LiveTurnStatus::Cancelled
                } else {
                    LiveTurnStatus::Failed
                },
                json!({"status": "error", "error": {"code": e.code, "message": e.message}}),
            ),
        };
        {
            let mut st = turn.lock();
            // Any approval still parked fails closed now.
            st.pending.clear();
            st.reviews.clear();
            st.parked.clear();
            st.steer = None;
            // Final state first, so a reader woken by `turn_finished` sees it.
            st.status = status;
            st.result = Some(payload.clone());
            st.finished_at_ms = Some(now_ms());
        }
        let consumed = std::mem::take(&mut turn.lock().consumed_steers);
        turn.push(json!({"type": "turn_finished", "consumed_steers": consumed, "status": status, "result": payload}));
        turn.notify.lock().unwrap_or_else(|p| p.into_inner()).take();
    }

    /// `provider.turn.steer`.
    pub fn steer(&self, turn_id: &str, input: &str) -> Result<Value, HubError> {
        if input.is_empty() || input.len() > MAX_STEER_BYTES || input.contains('\0') {
            return Err(HubError::invalid(format!(
                "steering input must be 1-{MAX_STEER_BYTES} bytes"
            )));
        }
        let turn = self.get(turn_id)?;
        let id = uuid::Uuid::now_v7().to_string();
        let (ack, received) = mpsc::channel();
        let sent = {
            let st = turn.lock();
            if st.status != LiveTurnStatus::Running {
                return Err(HubError::conflict("the turn has finished"));
            }
            st.steer.as_ref().is_some_and(|tx| {
                tx.send(Steer {
                    id: id.clone(),
                    text: input.to_owned(),
                    ack,
                })
                .is_ok()
            })
        };
        if !sent {
            return Err(HubError::conflict("the turn no longer accepts steering"));
        }
        turn.push(json!({"type": "steer_queued", "bytes": input.len()}));
        let delivered = received.recv_timeout(Duration::from_millis(350)).is_ok();
        Ok(
            json!({"turn_id": turn_id, "message_id":id, "queued": !delivered, "delivered":delivered}),
        )
    }

    pub fn begin_drive(&self, workflow: &str) {
        self.drives
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(workflow.to_owned(), TurnControl::new());
    }
    pub fn end_drive(&self, workflow: &str) {
        self.drives
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(workflow);
    }
    pub fn cancel_workflow(&self, workflow: &str) {
        if let Some(control) = self
            .drives
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(workflow)
        {
            control.cancel();
        }
        for turn in self.lock().values().filter(|t| t.workflow_id == workflow) {
            turn.control.cancel();
        }
    }

    /// `provider.turn.cancel`.
    pub fn cancel(&self, turn_id: &str) -> Result<Value, HubError> {
        let turn = self.get(turn_id)?;
        let running = turn.lock().status == LiveTurnStatus::Running;
        if running && !turn.control.is_cancelled() {
            turn.control.cancel();
            turn.push(json!({"type": "cancel_requested"}));
        }
        Ok(json!({"turn_id": turn_id, "cancelled": running}))
    }

    /// `provider.turn.approval.respond`.
    pub fn respond(
        &self,
        turn_id: &str,
        request_id: &str,
        choice: ApprovalChoice,
        reason: Option<&str>,
    ) -> Result<Value, HubError> {
        let turn = self.get(turn_id)?;
        let decision = choice.decision(reason);
        let tx = {
            let mut st = turn.lock();
            st.pending.remove(request_id).map(|(_, tx)| tx)
        };
        let Some(tx) = tx else {
            return Err(HubError::not_found(
                "no pending approval with that request_id (it may have timed out)",
            ));
        };
        let delivered = tx.send(decision.clone()).is_ok();
        turn.push(json!({
            "type": "approval_resolved", "request_id": request_id,
            "decision": decision, "cause": if delivered { "operator" } else { "disconnected" },
        }));
        if !delivered {
            return Err(HubError::conflict("the approval was no longer awaited"));
        }
        Ok(json!({"turn_id": turn_id, "request_id": request_id, "decision": decision}))
    }

    /// `provider.turn.events`: events with `seq > after_seq`, waiting up to `wait` for the
    /// first one while the turn runs.
    pub fn events(
        &self,
        turn_id: &str,
        after_seq: u64,
        limit: usize,
        wait: Duration,
    ) -> Result<Value, HubError> {
        let turn = self.get(turn_id)?;
        let limit = limit.clamp(1, MAX_EVENTS_PAGE);
        let deadline = Instant::now() + wait.min(MAX_EVENTS_WAIT);
        let mut st = turn.lock();
        loop {
            let has_new = st.events.back().is_some_and(|e| e.seq > after_seq);
            if has_new || st.status != LiveTurnStatus::Running {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            st = turn
                .changed
                .wait_timeout(st, left)
                .map(|(g, _)| g)
                .unwrap_or_else(|p| p.into_inner().0);
        }
        let first_seq = st.events.front().map_or(st.next_seq, |e| e.seq);
        let page: Vec<&BufferedEvent> = st
            .events
            .iter()
            .filter(|e| e.seq > after_seq)
            .take(limit)
            .collect();
        let next = page
            .last()
            .map_or(after_seq.max(first_seq.saturating_sub(1)), |e| e.seq);
        let has_more = st.events.back().is_some_and(|e| e.seq > next);
        let mut pending: Vec<&PendingApproval> = st.pending.values().map(|(p, _)| p).collect();
        pending.sort_by_key(|p| p.requested_at_ms);
        Ok(json!({
            "turn_id": turn.turn_id,
            "workflow_id": turn.workflow_id,
            "status": st.status,
            "events": page,
            "next_after_seq": next,
            "has_more": has_more,
            "gap": after_seq.saturating_add(1) < first_seq,
            "dropped": st.dropped,
            "pending_approvals": pending,
            "result": st.result,
        }))
    }

    /// Live and recently finished turns.
    pub fn list(&self) -> Value {
        let map = self.lock();
        let mut turns: Vec<Value> = map
            .values()
            .map(|t| {
                let st = t.lock();
                json!({
                    "turn_id": t.turn_id, "workflow_id": t.workflow_id, "status": st.status,
                    "project_id": t.project_id, "sub_thread_id": t.sub_thread_id,
                    "started_at_ms": t.started_at_ms, "finished_at_ms": st.finished_at_ms,
                    "pending_approvals": st.pending.len(),
                })
            })
            .collect();
        turns.sort_by_key(|v| v["started_at_ms"].as_i64().unwrap_or(0));
        json!({"turns": turns})
    }

    /// Cancels every running turn (daemon shutdown).
    pub fn cancel_all(&self) {
        for t in self.lock().values() {
            t.control.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn immediate_answer_is_consumed_once_in_either_callback_order() {
        for event_first in [false, true] {
            let registry = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
            let weak = Arc::downgrade(&registry);
            let notify: TurnNotifier = Arc::new(move |id, event| {
                if kind_of(&event.event) == "approval_requested" {
                    weak.upgrade()
                        .unwrap()
                        .respond(id, "1", ApprovalChoice::AllowOnce, None)
                        .unwrap();
                }
            });
            let spec: TurnStartSpec =
                serde_json::from_value(json!({"workflow_id":"w", "input":"test"})).unwrap();
            let (turn, exec) = registry
                .register(
                    Arc::new(tamma_decide::RulesEngine),
                    &spec.turn_spec(),
                    None,
                    true,
                    Duration::from_secs(1),
                    None,
                    Some(notify),
                )
                .unwrap();
            let req: ApprovalRequest =
                serde_json::from_value(json!({"tool_name":"Write","request_id":"1"})).unwrap();
            if event_first {
                exec.sink
                    .on_event(TurnEvent::ApprovalRequested(req.clone()));
            }
            assert_eq!(exec.decide(&req), ApprovalDecision::AllowOnce);
            exec.sink
                .on_event(TurnEvent::ApprovalRequested(req.clone()));
            assert!(!exec.decide(&req).is_allow());
            assert!(turn.lock().pending.is_empty());
            assert_eq!(
                turn.lock()
                    .events
                    .iter()
                    .filter(|e| kind_of(&e.event) == "approval_requested")
                    .count(),
                1
            );
        }
    }

    #[test]
    fn cancellation_timeout_and_disabled_interaction_deny() {
        for (interactive, cancel) in [(true, true), (true, false), (false, false)] {
            let registry = ActiveTurnRegistry::new(Arc::new(|_| {}));
            let spec: TurnStartSpec =
                serde_json::from_value(json!({"workflow_id":"w", "input":"test"})).unwrap();
            let (turn, exec) = registry
                .register(
                    Arc::new(tamma_decide::RulesEngine),
                    &spec.turn_spec(),
                    None,
                    interactive,
                    Duration::from_millis(10),
                    None,
                    None,
                )
                .unwrap();
            let req: ApprovalRequest =
                serde_json::from_value(json!({"tool_name":"Write","request_id":"1"})).unwrap();
            exec.sink
                .on_event(TurnEvent::ApprovalRequested(req.clone()));
            if cancel {
                turn.control.cancel();
            }
            assert!(!exec.decide(&req).is_allow());
            if !cancel {
                assert!(turn.lock().pending.is_empty());
            }
        }
    }

    #[test]
    fn approval_choices_and_stored_views() {
        assert_eq!(
            ApprovalChoice::AllowOnce.decision(None),
            ApprovalDecision::AllowOnce
        );
        assert!(!ApprovalChoice::Deny.decision(Some("no")).is_allow());
        let c: ApprovalChoice = serde_json::from_value(json!("allow_session")).unwrap();
        assert_eq!(c, ApprovalChoice::AllowSession);
        let v = stored_view(&json!({"type": "tool_call_started", "input": {"command": "rm -rf"}}));
        assert_eq!(v["input"]["bytes"], 20);
        let spec: TurnStartSpec = serde_json::from_value(
            json!({"workflow_id": "w", "input": "hi", "approval_timeout_ms": 5}),
        )
        .unwrap();
        assert!(spec.interactive);
        assert_eq!(spec.approval_timeout(), Duration::from_secs(1));
        assert!(serde_json::from_value::<TurnStartSpec>(
            json!({"workflow_id": "w", "input": "x", "bogus": 1})
        )
        .is_err());
    }
}
