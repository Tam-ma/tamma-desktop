//! Escalation backbone, Hard Stop guard, and cross-tier control-plane parity (Epic D15-6).
//!
//! This module implements three tightly coupled control-plane invariants across
//! [`Tier::Local`], [`Tier::Lite`], and [`Tier::Full`]:
//!
//! 1. **Unified `escalation` lifecycle:** Replaces one-way `*.ESCALATED` events with a tracked
//!    state machine: `ESCALATION.OPENED` -> `ESCALATION.REMINDED` / `ESCALATION.TIER_RAISED` ->
//!    `ESCALATION.RESOLVED` (setting `needs_human_cleared: true` and clearing
//!    `tamma:needs-human`).
//! 2. **Hard Stop guard (`FLOW.INTERRUPTION.RECORDED`):** If the user Stopped/cancelled a run
//!    before or during an active escalation, `ESCALATION.RESOLVED` **never auto-resumes** the
//!    source run. The open `FLOW.INTERRUPTION.RECORDED` record persists across daemon restarts
//!    until the user explicitly chooses [`InterruptionChoice::Continue`] or
//!    [`InterruptionChoice::LeaveIt`].
//! 3. **Cross-tier control-plane parity:** Canonical `ORC.MESSAGE.APPENDED` narration,
//!    [`CancellationToken`] Stop teardown, mid-run Intervention (steer/skip with
//!    insist-once-never-force on risky skips), unconditional refusal of hard local safety
//!    invariants (broken check pin, secret push, sandbox escape), and restart-safe state
//!    serialization.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub use tamma_core::roles::Tier;

use crate::error::{Result, WorkflowError};

/// Escalation lifecycle event: a new escalation opened and applied `tamma:needs-human`.
pub const ESCALATION_OPENED: &str = "ESCALATION.OPENED";
/// Escalation lifecycle event: a reminder fired while awaiting resolution.
pub const ESCALATION_REMINDED: &str = "ESCALATION.REMINDED";
/// Escalation lifecycle event: SLA missed and escalation moved to a higher tier.
pub const ESCALATION_TIER_RAISED: &str = "ESCALATION.TIER_RAISED";
/// Escalation lifecycle event: escalation resolved and cleared `tamma:needs-human`.
pub const ESCALATION_RESOLVED: &str = "ESCALATION.RESOLVED";
/// Control-plane interruption record (Stop or skipped step), durable across restarts.
pub const FLOW_INTERRUPTION_RECORDED: &str = "FLOW.INTERRUPTION.RECORDED";
/// Canonical Desktop-projected orchestrator narration envelope.
pub const ORC_MESSAGE_APPENDED: &str = "ORC.MESSAGE.APPENDED";
/// Issue label managed by the escalation lifecycle.
pub const NEEDS_HUMAN_LABEL: &str = crate::issues::NEEDS_HUMAN_LABEL;

/// Hierarchical, thread-safe cancellation token used by the Stop path across all tiers.
///
/// Cancelling a parent token atomically marks itself and all child tokens cancelled. Any child
/// created from an already-cancelled parent starts cancelled immediately.
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    inner: Arc<CancelInner>,
}

#[derive(Debug, Default)]
struct CancelInner {
    cancelled: AtomicBool,
    children: Mutex<Vec<CancellationToken>>,
}

impl CancellationToken {
    /// Creates a new uncancelled token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a token that is already cancelled (used when restoring a Stopped run).
    pub fn cancelled() -> Self {
        let token = Self::new();
        token.cancel();
        token
    }

    /// Returns whether this token (or any ancestor) has been cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Cancels this token and every child token derived from it.
    pub fn cancel(&self) {
        if self.inner.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        let children = {
            let mut guard = self
                .inner
                .children
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            std::mem::take(&mut *guard)
        };
        for child in children {
            child.cancel();
        }
    }

    /// Derives a child token cancelled automatically when this token is cancelled.
    pub fn child_token(&self) -> Self {
        let child = Self::new();
        let mut guard = self
            .inner
            .children
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if self.is_cancelled() {
            child.cancel();
        } else {
            guard.push(child.clone());
        }
        child
    }
}

/// Escalation routing tier (`L1 -> L2 -> L3 -> OnCall`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum EscalationTier {
    #[default]
    L1,
    L2,
    L3,
    OnCall,
}

impl EscalationTier {
    /// Next escalation tier, or `None` when already at `OnCall`.
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::L1 => Some(Self::L2),
            Self::L2 => Some(Self::L3),
            Self::L3 => Some(Self::OnCall),
            Self::OnCall => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::L1 => "l1",
            Self::L2 => "l2",
            Self::L3 => "l3",
            Self::OnCall => "on_call",
        }
    }
}

/// State of an escalation record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EscalationStatus {
    Opened,
    Reminded,
    TierRaised,
    Resolved,
}

impl EscalationStatus {
    pub const fn is_open(self) -> bool {
        !matches!(self, Self::Resolved)
    }
}

/// Durable escalation state tracked across reminders, tier raises, Stops, and restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EscalationRecord {
    pub escalation_id: String,
    pub source_run_id: String,
    pub project_id: String,
    pub tier: Tier,
    pub reason_code: String,
    pub escalation_tier: EscalationTier,
    pub status: EscalationStatus,
    pub reminder_count: u32,
    pub needs_human_active: bool,
    pub needs_human_cleared: bool,
    pub opened_at_ms: u64,
    pub last_reminded_at_ms: Option<u64>,
    pub resolved_at_ms: Option<u64>,
    pub resolved_by: Option<String>,
    pub resolution_duration_ms: Option<u64>,
    /// True whenever the source run was Stopped before or during this escalation.
    pub source_was_stopped: bool,
}

/// Outcome returned by [`ControlPlaneCoordinator::resolve_escalation`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EscalationResolution {
    pub escalation_id: String,
    pub source_run_id: String,
    pub needs_human_cleared: bool,
    /// True when the Hard Stop guard prevented auto-resuming the source run.
    pub stop_guard_engaged: bool,
    /// True only when the source run was NOT stopped and resumed automatically.
    pub auto_resumed: bool,
    /// Open `FLOW.INTERRUPTION.RECORDED` id kept open by the Hard Stop guard, if any.
    pub open_interruption_id: Option<String>,
}

/// Scope of a recorded flow interruption (`run` for Stop, `step` for skipped step).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptionScope {
    Run,
    Step,
}

impl InterruptionScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Step => "step",
        }
    }
}

/// Lifecycle state of a `FLOW.INTERRUPTION.RECORDED` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptionStatus {
    Open,
    Continued,
    LeftIt,
}

impl InterruptionStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Continued => "continued",
            Self::LeftIt => "left_it",
        }
    }
}

/// Explicit user decision required to close an open `FLOW.INTERRUPTION.RECORDED`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptionChoice {
    Continue,
    LeaveIt,
}

impl InterruptionChoice {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Continue => "Continue",
            Self::LeaveIt => "Leave it",
        }
    }
}

/// Durable `FLOW.INTERRUPTION.RECORDED` record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterruptionRecord {
    pub interruption_id: String,
    pub run_id: String,
    pub project_id: String,
    pub tier: Tier,
    pub scope: InterruptionScope,
    pub stage_id: String,
    pub reason: String,
    pub status: InterruptionStatus,
    pub recorded_at_ms: u64,
    pub resolved_at_ms: Option<u64>,
    pub choice: Option<InterruptionChoice>,
}

/// Delayed follow-up prompt presented after a Stop or daemon restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowUpPrompt {
    pub interruption_id: String,
    pub run_id: String,
    pub project_id: String,
    pub tier: Tier,
    pub prompt_text: String,
    pub choices: [InterruptionChoice; 2],
}

/// Execution status of a managed run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    PausedForEscalation,
    Stopped,
    Completed,
    Cancelled,
}

/// Where a mid-run intervention takes effect for a given tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterventionBoundary {
    /// Local tier steers or skips the current local stage directly.
    CurrentStage,
    /// Lite tier injects steers or skips at the next static-pack step boundary.
    NextStepBoundary,
    /// Full tier forwards the intervention to the Brain (`POST /v1/workflows/intervene`).
    BrainDirective,
}

/// Mid-run user intervention request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InterventionKind {
    /// Steer the active stage or next step boundary with an instruction.
    Steer { instruction: String },
    /// Request skipping a step. When `risky` is true, Tamma insists once before respecting the
    /// user's confirmed choice.
    SkipStep {
        step_id: String,
        risky: bool,
        risk_reason: Option<String>,
        confirmed: bool,
    },
    /// User declined a risky skip after seeing the insistence warning.
    DeclineRiskySkip { step_id: String },
}

/// Result of applying a mid-run intervention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum InterventionOutcome {
    /// Steer instruction accepted and queued/applied at the tier's boundary.
    Steered {
        boundary: InterventionBoundary,
        stage_id: String,
    },
    /// First attempt at a risky skip: Tamma explains the risk and asks once for confirmation.
    InsistOnce { step_id: String, warning: String },
    /// Step skipped (immediately for safe steps, or after user confirmation for risky steps).
    Skipped {
        boundary: InterventionBoundary,
        step_id: String,
        interruption_id: String,
        respected_after_insistence: bool,
    },
    /// User declined the risky skip after the insistence prompt; step remains active.
    KeptStep { step_id: String },
}

/// Hard local safety invariants that Tamma refuses unconditionally on every tier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SafetyInvariant {
    /// Check pin tampered with or missing base commit integrity.
    BrokenPin { pin_name: String },
    /// Attempt to stage or push a secret / credential value.
    SecretPush { secret_kind: String },
    /// Attempt to write outside the run's sandbox write root.
    SandboxEscape,
}

impl SafetyInvariant {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::BrokenPin { .. } => "SAFETY.PIN.BROKEN",
            Self::SecretPush { .. } => "SAFETY.SECRET.PUSH_BLOCKED",
            Self::SandboxEscape => "SAFETY.SANDBOX.ESCAPE_BLOCKED",
        }
    }
}

/// Outcome of a local safety check (always refuses hard invariants, even if user insists).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum SafetyDecision {
    Allowed,
    Refused {
        invariant: SafetyInvariant,
        code: String,
        unconditional: bool,
        message: String,
    },
}

/// Recorded control-plane event emitted by [`ControlPlaneCoordinator`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlPlaneEvent {
    pub seq: u64,
    pub event_type: String,
    pub tier: Tier,
    pub project_id: String,
    pub run_id: String,
    pub payload: Value,
}

/// Durable per-run state managed by [`ControlPlaneCoordinator`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedRun {
    pub run_id: String,
    pub project_id: String,
    pub tier: Tier,
    pub current_stage: String,
    pub status: RunStatus,
    pub stopped: bool,
    pub remote_cancel_requested: bool,
    pub executed_turns: u32,
    pub resumed_turns: u32,
    pub steer_instructions: Vec<String>,
    pub skipped_steps: Vec<String>,
    pub active_labels: BTreeSet<String>,
}

/// Serializable snapshot of the entire control plane for restart-safe persistence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlPlaneSnapshot {
    pub next_seq: u64,
    pub next_id: u64,
    pub runs: BTreeMap<String, ManagedRun>,
    pub escalations: BTreeMap<String, EscalationRecord>,
    pub interruptions: BTreeMap<String, InterruptionRecord>,
    pub insisted_steps: BTreeSet<(String, String)>,
    pub events: Vec<ControlPlaneEvent>,
}

/// Cross-tier control-plane coordinator unifying narration, escalation, Stop guard,
/// mid-run intervention, safety refusals, and restart-safe state persistence across
/// [`Tier::Local`], [`Tier::Lite`], and [`Tier::Full`].
#[derive(Debug)]
pub struct ControlPlaneCoordinator {
    next_seq: u64,
    next_id: u64,
    runs: BTreeMap<String, ManagedRun>,
    tokens: BTreeMap<String, CancellationToken>,
    escalations: BTreeMap<String, EscalationRecord>,
    interruptions: BTreeMap<String, InterruptionRecord>,
    insisted_steps: BTreeSet<(String, String)>,
    events: Vec<ControlPlaneEvent>,
}

impl Default for ControlPlaneCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl ControlPlaneCoordinator {
    /// Creates an empty control-plane coordinator.
    pub fn new() -> Self {
        Self {
            next_seq: 1,
            next_id: 1,
            runs: BTreeMap::new(),
            tokens: BTreeMap::new(),
            escalations: BTreeMap::new(),
            interruptions: BTreeMap::new(),
            insisted_steps: BTreeSet::new(),
            events: Vec::new(),
        }
    }

    /// Exports a restart-safe snapshot of all runs, escalations, interruptions, and events.
    pub fn snapshot(&self) -> ControlPlaneSnapshot {
        ControlPlaneSnapshot {
            next_seq: self.next_seq,
            next_id: self.next_id,
            runs: self.runs.clone(),
            escalations: self.escalations.clone(),
            interruptions: self.interruptions.clone(),
            insisted_steps: self.insisted_steps.clone(),
            events: self.events.clone(),
        }
    }

    /// Serializes the coordinator state to JSON for durable persistence.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string(&self.snapshot())?)
    }

    /// Restores the coordinator from a snapshot (simulated or real daemon restart).
    ///
    /// Hard Stop-guard guarantee:
    /// - Every `Stopped` run is restored with an already-cancelled [`CancellationToken`].
    /// - Open `FLOW.INTERRUPTION.RECORDED` rows remain `Open`.
    /// - Zero runs are auto-resumed and zero turns are executed during restore.
    pub fn restore(snapshot: ControlPlaneSnapshot) -> Self {
        let mut tokens = BTreeMap::new();
        for (run_id, run) in &snapshot.runs {
            let token =
                if run.stopped || matches!(run.status, RunStatus::Stopped | RunStatus::Cancelled) {
                    CancellationToken::cancelled()
                } else {
                    CancellationToken::new()
                };
            tokens.insert(run_id.clone(), token);
        }
        Self {
            next_seq: snapshot.next_seq,
            next_id: snapshot.next_id,
            runs: snapshot.runs,
            tokens,
            escalations: snapshot.escalations,
            interruptions: snapshot.interruptions,
            insisted_steps: snapshot.insisted_steps,
            events: snapshot.events,
        }
    }

    /// Restores the coordinator from a serialized JSON snapshot.
    pub fn from_json(raw: &str) -> Result<Self> {
        let snap: ControlPlaneSnapshot = serde_json::from_str(raw)?;
        Ok(Self::restore(snap))
    }

    /// Starts a new run on `tier` and emits the canonical start narration (`ORC.MESSAGE.APPENDED`).
    pub fn start_run(
        &mut self,
        run_id: impl Into<String>,
        project_id: impl Into<String>,
        tier: Tier,
        initial_stage: impl Into<String>,
    ) -> Result<CancellationToken> {
        let run_id = run_id.into();
        let project_id = project_id.into();
        let initial_stage = initial_stage.into();
        if self.runs.contains_key(&run_id) {
            return Err(WorkflowError::conflict(format!(
                "run `{run_id}` already exists"
            )));
        }
        let token = CancellationToken::new();
        let run = ManagedRun {
            run_id: run_id.clone(),
            project_id: project_id.clone(),
            tier,
            current_stage: initial_stage.clone(),
            status: RunStatus::Running,
            stopped: false,
            remote_cancel_requested: false,
            executed_turns: 0,
            resumed_turns: 0,
            steer_instructions: Vec::new(),
            skipped_steps: Vec::new(),
            active_labels: BTreeSet::new(),
        };
        self.runs.insert(run_id.clone(), run);
        self.tokens.insert(run_id.clone(), token.clone());
        self.emit_narration(
            &project_id,
            &run_id,
            tier,
            &initial_stage,
            format!(
                "Started run {run_id} on {} at stage {initial_stage}.",
                tier.as_str()
            ),
            None,
        );
        Ok(token)
    }

    /// Advances a running run to a new stage and emits canonical `ORC.MESSAGE.APPENDED` narration.
    pub fn advance_stage(&mut self, run_id: &str, stage_label: impl Into<String>) -> Result<()> {
        let stage_label = stage_label.into();
        if self.is_cancelled(run_id) {
            return Err(WorkflowError::conflict(format!(
                "cannot advance cancelled run `{run_id}`"
            )));
        }
        let (project_id, tier) = {
            let run = self.run_mut(run_id)?;
            if run.stopped || run.status != RunStatus::Running {
                return Err(WorkflowError::conflict(format!(
                    "cannot advance non-running run `{run_id}` (status: {:?})",
                    run.status
                )));
            }
            run.current_stage = stage_label.clone();
            (run.project_id.clone(), run.tier)
        };
        self.emit_narration(
            &project_id,
            run_id,
            tier,
            &stage_label,
            format!("Entering stage {stage_label}."),
            None,
        );
        Ok(())
    }

    /// Attempts to execute an agent/workflow turn on `run_id`.
    ///
    /// Enforces the Hard Stop guard: refuses to execute any turn if the run is Stopped,
    /// Cancelled, PausedForEscalation, has a cancelled [`CancellationToken`], or still has an
    /// open `Run`-scoped `FLOW.INTERRUPTION.RECORDED`.
    pub fn execute_turn(&mut self, run_id: &str, stage_label: &str) -> Result<u32> {
        if self.is_cancelled(run_id) {
            return Err(WorkflowError::conflict(format!(
                "run `{run_id}` cancellation token is cancelled"
            )));
        }
        if self.open_run_interruption_id(run_id).is_some() {
            return Err(WorkflowError::conflict(format!(
                "run `{run_id}` has an open interruption awaiting Continue or Leave it"
            )));
        }
        let run = self.run_mut(run_id)?;
        if run.stopped || run.status != RunStatus::Running {
            return Err(WorkflowError::conflict(format!(
                "run `{run_id}` is not runnable (status: {:?})",
                run.status
            )));
        }
        run.current_stage = stage_label.to_owned();
        run.executed_turns = run.executed_turns.saturating_add(1);
        Ok(run.executed_turns)
    }

    /// Opens an escalation for `source_run_id`, applies `tamma:needs-human`, and emits
    /// `ESCALATION.OPENED`.
    pub fn open_escalation(
        &mut self,
        source_run_id: &str,
        reason_code: impl Into<String>,
        now_ms: u64,
    ) -> Result<EscalationRecord> {
        let reason_code = reason_code.into();
        let (project_id, tier, stage_label, source_was_stopped) = {
            let run = self.run_mut(source_run_id)?;
            let was_stopped = run.stopped || run.status == RunStatus::Stopped;
            if !was_stopped {
                run.status = RunStatus::PausedForEscalation;
            }
            run.active_labels.insert(NEEDS_HUMAN_LABEL.to_owned());
            (
                run.project_id.clone(),
                run.tier,
                run.current_stage.clone(),
                was_stopped,
            )
        };
        let escalation_id = self.alloc_id("esc");
        let record = EscalationRecord {
            escalation_id: escalation_id.clone(),
            source_run_id: source_run_id.to_owned(),
            project_id: project_id.clone(),
            tier,
            reason_code: reason_code.clone(),
            escalation_tier: EscalationTier::L1,
            status: EscalationStatus::Opened,
            reminder_count: 0,
            needs_human_active: true,
            needs_human_cleared: false,
            opened_at_ms: now_ms,
            last_reminded_at_ms: None,
            resolved_at_ms: None,
            resolved_by: None,
            resolution_duration_ms: None,
            source_was_stopped,
        };
        self.escalations
            .insert(escalation_id.clone(), record.clone());
        self.push_event(
            ESCALATION_OPENED,
            tier,
            &project_id,
            source_run_id,
            json!({
                "escalation_id": escalation_id,
                "source_run_id": source_run_id,
                "project_id": project_id,
                "tier": tier.as_str(),
                "escalation_tier": EscalationTier::L1.as_str(),
                "reason_code": reason_code,
                "needs_human_label": NEEDS_HUMAN_LABEL,
                "opened_at_ms": now_ms,
            }),
        );
        self.emit_narration(
            &project_id,
            source_run_id,
            tier,
            &stage_label,
            format!(
                "Escalation {escalation_id} opened ({reason_code}); awaiting human resolution."
            ),
            None,
        );
        Ok(record)
    }

    /// Records a backoff reminder on an open escalation and emits `ESCALATION.REMINDED`.
    pub fn remind_escalation(
        &mut self,
        escalation_id: &str,
        now_ms: u64,
    ) -> Result<EscalationRecord> {
        let updated = {
            let esc = self.escalation_mut(escalation_id)?;
            if !esc.status.is_open() {
                return Err(WorkflowError::conflict(format!(
                    "escalation `{escalation_id}` is already resolved"
                )));
            }
            esc.status = EscalationStatus::Reminded;
            esc.reminder_count = esc.reminder_count.saturating_add(1);
            esc.last_reminded_at_ms = Some(now_ms);
            esc.clone()
        };
        self.push_event(
            ESCALATION_REMINDED,
            updated.tier,
            &updated.project_id,
            &updated.source_run_id,
            json!({
                "escalation_id": updated.escalation_id,
                "source_run_id": updated.source_run_id,
                "escalation_tier": updated.escalation_tier.as_str(),
                "reminder_count": updated.reminder_count,
                "reminded_at_ms": now_ms,
            }),
        );
        Ok(updated)
    }

    /// Raises an open escalation to a higher SLA tier and emits `ESCALATION.TIER_RAISED`.
    pub fn raise_escalation_tier(
        &mut self,
        escalation_id: &str,
        next_tier: Option<EscalationTier>,
        now_ms: u64,
    ) -> Result<EscalationRecord> {
        let (from_tier, updated) = {
            let esc = self.escalation_mut(escalation_id)?;
            if !esc.status.is_open() {
                return Err(WorkflowError::conflict(format!(
                    "escalation `{escalation_id}` is already resolved"
                )));
            }
            let target = match next_tier {
                Some(t) if t > esc.escalation_tier => t,
                Some(t) => {
                    return Err(WorkflowError::invalid(format!(
                        "cannot raise escalation `{escalation_id}` from {:?} to {:?}",
                        esc.escalation_tier, t
                    )));
                }
                None => esc.escalation_tier.next().ok_or_else(|| {
                    WorkflowError::conflict(format!(
                        "escalation `{escalation_id}` is already at the highest tier"
                    ))
                })?,
            };
            let prev = esc.escalation_tier;
            esc.escalation_tier = target;
            esc.status = EscalationStatus::TierRaised;
            (prev, esc.clone())
        };
        self.push_event(
            ESCALATION_TIER_RAISED,
            updated.tier,
            &updated.project_id,
            &updated.source_run_id,
            json!({
                "escalation_id": updated.escalation_id,
                "source_run_id": updated.source_run_id,
                "from_tier": from_tier.as_str(),
                "to_tier": updated.escalation_tier.as_str(),
                "raised_at_ms": now_ms,
            }),
        );
        Ok(updated)
    }

    /// Resolves an open escalation, clears `tamma:needs-human` (`needs_human_cleared: true`),
    /// and enforces the **Hard Stop guard**:
    ///
    /// If the source run was Stopped/cancelled before or during the escalation (or has an open
    /// `FLOW.INTERRUPTION.RECORDED`), `ESCALATION.RESOLVED` **never auto-resumes** the source run.
    pub fn resolve_escalation(
        &mut self,
        escalation_id: &str,
        actor: impl Into<String>,
        now_ms: u64,
    ) -> Result<EscalationResolution> {
        let actor = actor.into();
        let source_run_id = self.escalation(escalation_id)?.source_run_id.clone();
        let open_interruption_id = self.open_run_interruption_id(&source_run_id);
        let token_cancelled = self.is_cancelled(&source_run_id);
        let run_stopped = self.runs.get(&source_run_id).is_some_and(|r| {
            r.stopped || matches!(r.status, RunStatus::Stopped | RunStatus::Cancelled)
        });

        let (project_id, tier, duration_ms, stop_guard_engaged) = {
            let esc = self.escalation_mut(escalation_id)?;
            if !esc.status.is_open() {
                return Err(WorkflowError::conflict(format!(
                    "escalation `{escalation_id}` is already resolved"
                )));
            }
            let stop_guard = esc.source_was_stopped
                || run_stopped
                || token_cancelled
                || open_interruption_id.is_some();
            let dur = now_ms.saturating_sub(esc.opened_at_ms);
            esc.status = EscalationStatus::Resolved;
            esc.needs_human_active = false;
            esc.needs_human_cleared = true;
            esc.resolved_at_ms = Some(now_ms);
            esc.resolved_by = Some(actor.clone());
            esc.resolution_duration_ms = Some(dur);
            esc.source_was_stopped = stop_guard;
            (esc.project_id.clone(), esc.tier, dur, stop_guard)
        };

        let auto_resumed = if let Some(run) = self.runs.get_mut(&source_run_id) {
            run.active_labels.remove(NEEDS_HUMAN_LABEL);
            if stop_guard_engaged {
                // Hard Stop guard: NEVER auto-resume a stopped run.
                false
            } else if run.status == RunStatus::PausedForEscalation {
                run.status = RunStatus::Running;
                true
            } else {
                false
            }
        } else {
            false
        };

        self.push_event(
            ESCALATION_RESOLVED,
            tier,
            &project_id,
            &source_run_id,
            json!({
                "escalation_id": escalation_id,
                "source_run_id": source_run_id,
                "project_id": project_id,
                "tier": tier.as_str(),
                "resolved_by": actor,
                "duration_ms": duration_ms,
                "needs_human_cleared": true,
                "needs_human_label_removed": NEEDS_HUMAN_LABEL,
                "stop_guard_engaged": stop_guard_engaged,
                "auto_resumed": auto_resumed,
            }),
        );

        Ok(EscalationResolution {
            escalation_id: escalation_id.to_owned(),
            source_run_id,
            needs_human_cleared: true,
            stop_guard_engaged,
            auto_resumed,
            open_interruption_id,
        })
    }

    /// Stops `run_id`: cancels its [`CancellationToken`], records an open
    /// `FLOW.INTERRUPTION.RECORDED`, flags any open escalation with `source_was_stopped = true`,
    /// requests remote cancel on Lite/Full, and narrates the clean stop via `ORC.MESSAGE.APPENDED`.
    pub fn stop_run(
        &mut self,
        run_id: &str,
        reason: impl Into<String>,
        now_ms: u64,
    ) -> Result<InterruptionRecord> {
        let reason = reason.into();
        if let Some(tok) = self.tokens.get(run_id) {
            tok.cancel();
        }
        let (project_id, tier, stage_id) = {
            let run = self.run_mut(run_id)?;
            run.stopped = true;
            run.status = RunStatus::Stopped;
            if tier_for_remote_cancel(run.tier) {
                run.remote_cancel_requested = true;
            }
            (run.project_id.clone(), run.tier, run.current_stage.clone())
        };

        for esc in self.escalations.values_mut() {
            if esc.source_run_id == run_id && esc.status.is_open() {
                esc.source_was_stopped = true;
            }
        }

        // Reuse any already-open run interruption so repeated Stop clicks stay idempotent.
        if let Some(existing_id) = self.open_run_interruption_id(run_id) {
            if let Some(existing) = self.interruptions.get(&existing_id) {
                return Ok(existing.clone());
            }
        }

        let interruption_id = self.alloc_id("intr");
        let record = InterruptionRecord {
            interruption_id: interruption_id.clone(),
            run_id: run_id.to_owned(),
            project_id: project_id.clone(),
            tier,
            scope: InterruptionScope::Run,
            stage_id: stage_id.clone(),
            reason: reason.clone(),
            status: InterruptionStatus::Open,
            recorded_at_ms: now_ms,
            resolved_at_ms: None,
            choice: None,
        };
        self.interruptions
            .insert(interruption_id.clone(), record.clone());
        self.push_event(
            FLOW_INTERRUPTION_RECORDED,
            tier,
            &project_id,
            run_id,
            json!({
                "interruption_id": interruption_id,
                "run_id": run_id,
                "project_id": project_id,
                "tier": tier.as_str(),
                "scope": InterruptionScope::Run.as_str(),
                "stage_id": stage_id,
                "reason": reason,
                "status": InterruptionStatus::Open.as_str(),
                "recorded_at_ms": now_ms,
            }),
        );
        self.emit_narration(
            &project_id,
            run_id,
            tier,
            &stage_id,
            format!("Stopped run {run_id} cleanly ({reason})."),
            None,
        );
        Ok(record)
    }

    /// Produces a delayed follow-up prompt for the next chat turn or run start when `project_id`
    /// has an open `Run`-scoped `FLOW.INTERRUPTION.RECORDED`.
    ///
    /// Never auto-resumes the stopped run: emits an `ORC.MESSAGE.APPENDED` prompt offering
    /// explicit **Continue** or **Leave it** choices and leaves `resumed_turns` unchanged.
    pub fn delayed_followup(&mut self, project_id: &str) -> Option<FollowUpPrompt> {
        let open = self
            .interruptions
            .values()
            .find(|i| {
                i.project_id == project_id
                    && i.scope == InterruptionScope::Run
                    && i.status == InterruptionStatus::Open
            })?
            .clone();

        let prompt_text = format!(
            "Run {} was stopped at stage {}. Would you like to Continue or Leave it?",
            open.run_id, open.stage_id
        );
        self.emit_narration(
            &open.project_id,
            &open.run_id,
            open.tier,
            &open.stage_id,
            prompt_text.clone(),
            Some([
                InterruptionChoice::Continue.label(),
                InterruptionChoice::LeaveIt.label(),
            ]),
        );

        Some(FollowUpPrompt {
            interruption_id: open.interruption_id,
            run_id: open.run_id,
            project_id: open.project_id,
            tier: open.tier,
            prompt_text,
            choices: [InterruptionChoice::Continue, InterruptionChoice::LeaveIt],
        })
    }

    /// Records the user's explicit [`InterruptionChoice`] (`Continue` or `LeaveIt`) on an open
    /// interruption.
    pub fn choose_interruption(
        &mut self,
        interruption_id: &str,
        choice: InterruptionChoice,
        now_ms: u64,
    ) -> Result<InterruptionRecord> {
        let updated = {
            let intr = self.interruption_mut(interruption_id)?;
            if intr.status != InterruptionStatus::Open {
                return Err(WorkflowError::conflict(format!(
                    "interruption `{interruption_id}` is already closed ({:?})",
                    intr.status
                )));
            }
            intr.choice = Some(choice);
            intr.resolved_at_ms = Some(now_ms);
            intr.status = match choice {
                InterruptionChoice::Continue => InterruptionStatus::Continued,
                InterruptionChoice::LeaveIt => InterruptionStatus::LeftIt,
            };
            intr.clone()
        };

        let run_id = updated.run_id.clone();
        match choice {
            InterruptionChoice::Continue => {
                self.tokens.insert(run_id.clone(), CancellationToken::new());
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.stopped = false;
                    run.status = RunStatus::Running;
                    run.resumed_turns = run.resumed_turns.saturating_add(1);
                }
                self.emit_narration(
                    &updated.project_id,
                    &run_id,
                    updated.tier,
                    &updated.stage_id,
                    format!("Continuing run {run_id} as requested."),
                    None,
                );
            }
            InterruptionChoice::LeaveIt => {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.stopped = true;
                    run.status = RunStatus::Cancelled;
                }
                self.emit_narration(
                    &updated.project_id,
                    &run_id,
                    updated.tier,
                    &updated.stage_id,
                    format!("Left run {run_id} stopped and closed it cleanly."),
                    None,
                );
            }
        }

        Ok(updated)
    }

    /// Handles mid-run intervention (steer or skip) with tier parity and insist-once-never-force
    /// semantics on risky skips.
    pub fn intervene(
        &mut self,
        run_id: &str,
        kind: InterventionKind,
        now_ms: u64,
    ) -> Result<InterventionOutcome> {
        let (project_id, tier, stage_id) = {
            let run = self.run(run_id)?;
            if run.stopped
                || matches!(
                    run.status,
                    RunStatus::Stopped | RunStatus::Cancelled | RunStatus::Completed
                )
            {
                return Err(WorkflowError::conflict(format!(
                    "cannot intervene on inactive run `{run_id}` (status: {:?})",
                    run.status
                )));
            }
            (run.project_id.clone(), run.tier, run.current_stage.clone())
        };
        let boundary = intervention_boundary(tier);

        match kind {
            InterventionKind::Steer { instruction } => {
                if instruction.trim().is_empty() {
                    return Err(WorkflowError::invalid("steer instruction cannot be empty"));
                }
                self.run_mut(run_id)?
                    .steer_instructions
                    .push(instruction.clone());
                self.emit_narration(
                    &project_id,
                    run_id,
                    tier,
                    &stage_id,
                    format!("Applied mid-run steer at {stage_id}: {instruction}"),
                    None,
                );
                Ok(InterventionOutcome::Steered { boundary, stage_id })
            }
            InterventionKind::SkipStep {
                step_id,
                risky,
                risk_reason,
                confirmed,
            } => {
                if step_id.trim().is_empty() {
                    return Err(WorkflowError::invalid("step_id cannot be empty"));
                }
                let key = (run_id.to_owned(), step_id.clone());
                if risky {
                    let already_insisted = self.insisted_steps.contains(&key);
                    if !already_insisted || !confirmed {
                        self.insisted_steps.insert(key);
                        let why = risk_reason
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or("skipping this step reduces verification coverage");
                        let warning = format!(
                            "Skipping `{step_id}` is risky ({why}). Confirm once if you still want to skip it."
                        );
                        self.emit_narration(
                            &project_id,
                            run_id,
                            tier,
                            &stage_id,
                            warning.clone(),
                            Some(["Skip anyway", "Keep step"]),
                        );
                        return Ok(InterventionOutcome::InsistOnce { step_id, warning });
                    }
                    // Second call with confirmation: respect the user's choice, never force.
                    self.insisted_steps.remove(&key);
                }

                let interruption_id = self.alloc_id("intr");
                let record = InterruptionRecord {
                    interruption_id: interruption_id.clone(),
                    run_id: run_id.to_owned(),
                    project_id: project_id.clone(),
                    tier,
                    scope: InterruptionScope::Step,
                    stage_id: step_id.clone(),
                    reason: if risky {
                        "user_confirmed_risky_skip".to_owned()
                    } else {
                        "user_requested_skip".to_owned()
                    },
                    status: InterruptionStatus::Continued,
                    recorded_at_ms: now_ms,
                    resolved_at_ms: Some(now_ms),
                    choice: Some(InterruptionChoice::Continue),
                };
                self.interruptions.insert(interruption_id.clone(), record);
                self.run_mut(run_id)?.skipped_steps.push(step_id.clone());
                self.push_event(
                    FLOW_INTERRUPTION_RECORDED,
                    tier,
                    &project_id,
                    run_id,
                    json!({
                        "interruption_id": interruption_id,
                        "run_id": run_id,
                        "project_id": project_id,
                        "tier": tier.as_str(),
                        "scope": InterruptionScope::Step.as_str(),
                        "stage_id": step_id,
                        "risky": risky,
                        "status": InterruptionStatus::Continued.as_str(),
                        "recorded_at_ms": now_ms,
                    }),
                );
                self.emit_narration(
                    &project_id,
                    run_id,
                    tier,
                    &step_id,
                    format!("Skipped step `{step_id}` as requested."),
                    None,
                );
                Ok(InterventionOutcome::Skipped {
                    boundary,
                    step_id,
                    interruption_id,
                    respected_after_insistence: risky,
                })
            }
            InterventionKind::DeclineRiskySkip { step_id } => {
                self.insisted_steps
                    .remove(&(run_id.to_owned(), step_id.clone()));
                self.emit_narration(
                    &project_id,
                    run_id,
                    tier,
                    &stage_id,
                    format!("Keeping step `{step_id}` as requested."),
                    None,
                );
                Ok(InterventionOutcome::KeptStep { step_id })
            }
        }
    }

    /// Evaluates a hard local safety invariant (broken check pin, secret push, sandbox escape).
    ///
    /// Hard safety invariants are **unconditionally refused** across Local, Lite, and Full —
    /// `user_insisted == true` can never bypass them.
    pub fn enforce_safety_invariant(
        &mut self,
        run_id: &str,
        violation: Option<SafetyInvariant>,
        _user_insisted: bool,
    ) -> Result<SafetyDecision> {
        let (project_id, tier, stage_id) = {
            let run = self.run(run_id)?;
            (run.project_id.clone(), run.tier, run.current_stage.clone())
        };
        let Some(invariant) = violation else {
            return Ok(SafetyDecision::Allowed);
        };
        let code = invariant.code().to_owned();
        let message = match &invariant {
            SafetyInvariant::BrokenPin { pin_name } => format!(
                "Refused unconditionally ({code}): check pin `{pin_name}` does not match the pinned base commit."
            ),
            SafetyInvariant::SecretPush { secret_kind } => format!(
                "Refused unconditionally ({code}): secret payload ({secret_kind}) cannot be pushed or transmitted."
            ),
            SafetyInvariant::SandboxEscape => format!(
                "Refused unconditionally ({code}): write target escapes the run's sandbox root."
            ),
        };
        self.emit_narration(&project_id, run_id, tier, &stage_id, message.clone(), None);
        Ok(SafetyDecision::Refused {
            invariant,
            code,
            unconditional: true,
            message,
        })
    }

    /// Convenience guard that scans an outgoing push/diff snippet for held secrets or known
    /// credential token shapes and unconditionally refuses if detected.
    pub fn guard_secret_push(
        &mut self,
        run_id: &str,
        staged_content: &str,
        user_insisted: bool,
    ) -> Result<SafetyDecision> {
        let violation = if contains_secret_material(staged_content) {
            Some(SafetyInvariant::SecretPush {
                secret_kind: "detected_credential".to_owned(),
            })
        } else {
            None
        };
        self.enforce_safety_invariant(run_id, violation, user_insisted)
    }

    /// Convenience guard that verifies a pinned check digest against its expected base-commit
    /// digest and unconditionally refuses if mismatched.
    pub fn guard_check_pin(
        &mut self,
        run_id: &str,
        pin_name: &str,
        expected_sha256: &str,
        actual_sha256: &str,
        user_insisted: bool,
    ) -> Result<SafetyDecision> {
        let violation = if expected_sha256.is_empty() || expected_sha256 != actual_sha256 {
            Some(SafetyInvariant::BrokenPin {
                pin_name: pin_name.to_owned(),
            })
        } else {
            None
        };
        self.enforce_safety_invariant(run_id, violation, user_insisted)
    }

    /// Returns the managed run state, if present.
    pub fn run(&self, run_id: &str) -> Result<&ManagedRun> {
        self.runs
            .get(run_id)
            .ok_or_else(|| WorkflowError::not_found(format!("unknown run `{run_id}`")))
    }

    /// Returns the escalation record, if present.
    pub fn escalation(&self, escalation_id: &str) -> Result<&EscalationRecord> {
        self.escalations.get(escalation_id).ok_or_else(|| {
            WorkflowError::not_found(format!("unknown escalation `{escalation_id}`"))
        })
    }

    /// Returns an interruption record, if present.
    pub fn interruption(&self, interruption_id: &str) -> Result<&InterruptionRecord> {
        self.interruptions.get(interruption_id).ok_or_else(|| {
            WorkflowError::not_found(format!("unknown interruption `{interruption_id}`"))
        })
    }

    /// Lists all open `Run`-scoped interruptions for `project_id`.
    pub fn open_interruptions(&self, project_id: &str) -> Vec<&InterruptionRecord> {
        self.interruptions
            .values()
            .filter(|i| {
                i.project_id == project_id
                    && i.scope == InterruptionScope::Run
                    && i.status == InterruptionStatus::Open
            })
            .collect()
    }

    /// Returns whether the run's [`CancellationToken`] is currently cancelled.
    pub fn is_cancelled(&self, run_id: &str) -> bool {
        self.tokens
            .get(run_id)
            .is_some_and(CancellationToken::is_cancelled)
    }

    /// Returns all emitted control-plane events in commit order.
    pub fn events(&self) -> &[ControlPlaneEvent] {
        &self.events
    }

    /// Returns all emitted events matching `event_type`.
    pub fn events_of<'a>(&'a self, event_type: &'a str) -> Vec<&'a ControlPlaneEvent> {
        self.events
            .iter()
            .filter(|e| e.event_type == event_type)
            .collect()
    }

    fn run_mut(&mut self, run_id: &str) -> Result<&mut ManagedRun> {
        self.runs
            .get_mut(run_id)
            .ok_or_else(|| WorkflowError::not_found(format!("unknown run `{run_id}`")))
    }

    fn escalation_mut(&mut self, escalation_id: &str) -> Result<&mut EscalationRecord> {
        self.escalations.get_mut(escalation_id).ok_or_else(|| {
            WorkflowError::not_found(format!("unknown escalation `{escalation_id}`"))
        })
    }

    fn interruption_mut(&mut self, interruption_id: &str) -> Result<&mut InterruptionRecord> {
        self.interruptions.get_mut(interruption_id).ok_or_else(|| {
            WorkflowError::not_found(format!("unknown interruption `{interruption_id}`"))
        })
    }

    fn open_run_interruption_id(&self, run_id: &str) -> Option<String> {
        self.interruptions
            .values()
            .find(|i| {
                i.run_id == run_id
                    && i.scope == InterruptionScope::Run
                    && i.status == InterruptionStatus::Open
            })
            .map(|i| i.interruption_id.clone())
    }

    fn alloc_id(&mut self, prefix: &str) -> String {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        format!("{prefix}-{id}")
    }

    fn push_event(
        &mut self,
        event_type: &str,
        tier: Tier,
        project_id: &str,
        run_id: &str,
        payload: Value,
    ) {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.events.push(ControlPlaneEvent {
            seq,
            event_type: event_type.to_owned(),
            tier,
            project_id: project_id.to_owned(),
            run_id: run_id.to_owned(),
            payload,
        });
    }

    fn emit_narration(
        &mut self,
        project_id: &str,
        run_id: &str,
        tier: Tier,
        stage_label: &str,
        text: String,
        options: Option<[&str; 2]>,
    ) {
        let mut payload = json!({
            "projectId": project_id,
            "author": "orc",
            "runId": run_id,
            "stageLabel": stage_label,
            "tier": tier.as_str(),
            "text": text,
        });
        if let Some(opts) = options {
            if let Some(map) = payload.as_object_mut() {
                map.insert("asks".to_owned(), Value::Bool(true));
                map.insert("options".to_owned(), json!(opts));
            }
        }
        self.push_event(ORC_MESSAGE_APPENDED, tier, project_id, run_id, payload);
    }
}

const fn tier_for_remote_cancel(tier: Tier) -> bool {
    matches!(tier, Tier::Lite | Tier::Full)
}

const fn intervention_boundary(tier: Tier) -> InterventionBoundary {
    match tier {
        Tier::Local => InterventionBoundary::CurrentStage,
        Tier::Lite => InterventionBoundary::NextStepBoundary,
        Tier::Full => InterventionBoundary::BrainDirective,
    }
}

/// Checks whether `text` contains a known credential shape or any secret held in memory by
/// `tamma-secrets`.
pub fn contains_secret_material(text: &str) -> bool {
    tamma_secrets::guard::content_has_secret(text.as_bytes())
        || tamma_core::redact::redact_known_tokens(text) != text
}
