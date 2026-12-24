//! Shared decision module: pure types, deterministic escalation/refusal,
//! tighten-only enforcement, pluggable [`Decider`] trait, and abstract audit events.
//!
//! Both `tamma-workflows` and `tamma-providers` depend on `tamma-decide`, so the
//! policy-free interface lives here and is re-exported by `tamma_workflows::decision`.

mod engine;
mod forks;
mod jev;
mod rules;

use std::collections::BTreeSet;
use std::fmt::{self, Debug};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::matrix::{
    shipped_matrix, ActionAffects, ActionCost, ActionScope, ActionUndo, ActionVerb, ActionWhere,
    Classification, LevelSource, MatchedBy, MatrixAction, PartDecision,
};
use crate::state::{DecisionState, StageKind};

pub use engine::{forecast_planned_actions, Decider, DeciderOutcome, DecisionModule};
pub use forks::{
    asks_person, decide_fork, fork_choice_label, ForkAsk, ForkFacts, ForkOutcome, ForkSource,
    WorkflowFork, CHOICE_ANSWER, CHOICE_ASK_PERSON, CHOICE_DECLINE, CHOICE_FIX, CHOICE_LARGE,
    CHOICE_MEDIUM, CHOICE_NORMAL, CHOICE_ONCE_MORE, CHOICE_QUIET, CHOICE_REPAIR, CHOICE_REPLAN,
    CHOICE_SMALL, CHOICE_SPLIT, CHOICE_STOP_AND_ASK, CHOICE_URGENT,
};
pub use jev::{JevDecider, DEFAULT_ACT_CONFIDENCE};
pub use rules::RulesDecider;

/// Lowest valid user autonomy dial value.
pub const DIAL_MIN: u8 = 0;
/// Highest valid user autonomy dial value.
pub const DIAL_MAX: u8 = 100;
/// Internal sentinel (`DIAL_MAX + 1`): always escalates to a human at every dial.
pub const ALWAYS_HUMAN: u8 = 101;

/// Single canonical DCB event name emitted for every governed decision audit,
/// human resolution, and per-turn read-only summary (three-segment `AGGREGATE.ACTION.STATUS`).
pub const DECISION_MADE_EVENT: &str = "DECISION.AUDIT.MADE";

/// Fixed choice IDs for [`DecisionKind::ToolApproval`].
pub const CHOICE_ALLOW_ONCE: &str = "allow_once";
pub const CHOICE_ALLOW_SESSION: &str = "allow_session";
pub const CHOICE_DENY: &str = "deny";

/// Fixed choice IDs for [`DecisionKind::PlanAcceptance`] and [`DecisionKind::ReviewAcceptance`].
pub const CHOICE_ACCEPT: &str = "accept";
pub const CHOICE_REQUEST_REVISION: &str = "request_revision";
pub const CHOICE_REJECT: &str = "reject";

/// Fixed choice IDs for [`DecisionKind::Failure`].
pub const CHOICE_RETRY: &str = "retry";
pub const CHOICE_DEBUG: &str = "debug";
pub const CHOICE_SWITCH_AGENT: &str = "switch_agent";
pub const CHOICE_STOP_ESCALATE: &str = "stop_escalate";

/// Fixed choice IDs for [`DecisionKind::Completion`].
pub const CHOICE_DONE: &str = "done";
pub const CHOICE_NOT_FINISHED: &str = "not_finished";

/// Closed set of decision kinds governed by [`DecisionModule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    ToolApproval,
    PlanAcceptance,
    ReviewAcceptance,
    Failure,
    HelpRequest,
    Completion,
    PeerRequest,
    /// Workflow fork (#204): size after triage.
    TriageSize,
    /// Workflow fork (#204): recovery after a failure.
    FailureRecovery,
    /// Workflow fork (#204): what to do with a review's result.
    ReviewResult,
    /// Workflow fork (#204): repair the failing checks once more, or stop and ask.
    VerifyRepair,
    /// Workflow fork (#204): whether to notify, and at what level.
    NotificationLevel,
}

impl DecisionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToolApproval => "tool_approval",
            Self::PlanAcceptance => "plan_acceptance",
            Self::ReviewAcceptance => "review_acceptance",
            Self::Failure => "failure",
            Self::HelpRequest => "help_request",
            Self::Completion => "completion",
            Self::PeerRequest => "peer_request",
            Self::TriageSize => "triage_size",
            Self::FailureRecovery => "failure_recovery",
            Self::ReviewResult => "review_result",
            Self::VerifyRepair => "verify_repair",
            Self::NotificationLevel => "notification_level",
        }
    }
}

impl DecisionKind {
    /// True for the workflow forks of #204.
    pub const fn is_fork(self) -> bool {
        forks::WorkflowFork::from_kind(self).is_some()
    }
}

impl fmt::Display for DecisionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// High-level disposition of a [`Decision`], explicitly separating human escalation
/// from outright refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionOutcome {
    /// Automated choice (or user approval) may proceed.
    Proceed,
    /// Requires human judgement ("Needs you").
    Escalate,
    /// Refused outright without asking a human (e.g. non-interactive turn, denial, or timeout).
    Refuse,
}

impl DecisionOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proceed => "proceed",
            Self::Escalate => "escalate",
            Self::Refuse => "refuse",
        }
    }
}

impl fmt::Display for DecisionOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Identifies which decider produced the final [`Decision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeciderKind {
    Rules,
    LocalModel,
    FastDecisions,
    User,
    /// The Orchestrator answered an agent's ask itself, bound by a [`RouteRule`].
    Orchestrator,
    /// The rules allowed an ask they could not read once the Orchestrator's model named its
    /// actions ([`RouteRule::Unclear`]); the audit's `routing.judge` names the model, the
    /// engine's reason and the actions as the engine classed them.
    LlmJudged,
}

impl DeciderKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rules => "rules",
            Self::LocalModel => "local_model",
            Self::FastDecisions => "fast_decisions",
            Self::User => "user",
            Self::Orchestrator => "orchestrator",
            Self::LlmJudged => "llm_judged",
        }
    }
}

impl fmt::Display for DeciderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Closed vocabulary of machine-readable reason codes.
///
/// Every [`DecisionReason`] is rendered strictly from a [`ReasonCode`] and a fixed
/// plain-English template using only closed parameters (levels, dial, counts, or known
/// choice IDs), preventing free-text injection into audit events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonCode {
    WithinDial,
    ExceedsDial,
    UnknownAction,
    AlwaysHuman,
    OutOfScope,
    PolicyHumanRequired,
    PolicyDisabled,
    NoLegalChoice,
    BaselineIllegal,
    DeciderTightened,
    DeciderRefused,
    DeciderOverrodeLooser,
    DeciderOverrodeInvalid,
    DeciderDeferred,
    FastDecisionsDisabled,
    FastDecisionsTightened,
    FastDecisionsChosen,
    FastDecisionsFallback,
    NonInteractiveRefused,
    HumanResolved,
    ApprovalTimeout,
    TurnCancelled,
    ChannelClosed,
    HelpRequiresHuman,
    FailureRequiresReview,
    CompletionNeedsVerification,
    ReadOnlySummary,
    /// A project's Tamma aimed a change outside its own project's repositories.
    OutsideProject,
    /// A shell part whose program, or program and subcommand, the built-in command map does not
    /// know. It asks at every dial value and counts as a failure; the fix is a map entry.
    #[serde(rename = "ACTION.MISSING")]
    ActionMissing,
    /// Answered from a decision remembered for the project ([`crate::approval_memory`]).
    RememberedDecision,
    /// A rule the person set answered an always-ask: the project's monthly Juice budget.
    BudgetRule,
    /// The Orchestrator allowed an agent's ask below the dial: the act fits the step.
    OrchestratorAllowed,
    /// The Orchestrator refused an agent's ask below the dial: the act does not fit the step.
    OrchestratorRefused,
    /// The Orchestrator's model allowed an ask the rules could not prove safe.
    LlmJudgedAllowed,
    /// A workflow fork took the step its normal rule takes.
    ForkRule,
}

impl ReasonCode {
    pub const fn default_template(self) -> &'static str {
        match self {
            Self::WithinDial => "automated within autonomy dial",
            Self::ExceedsDial => "required level exceeds autonomy dial",
            Self::UnknownAction => "unknown action requires human approval",
            Self::AlwaysHuman => "action always requires human approval",
            Self::OutOfScope => "action is outside allowed scope",
            Self::PolicyHumanRequired => "policy requires human approval",
            Self::PolicyDisabled => "action disabled by policy",
            Self::NoLegalChoice => "no legal automated choice at current dial",
            Self::BaselineIllegal => "baseline choice is not legal at current dial",
            Self::DeciderTightened => "decider selected a more restrictive option",
            Self::DeciderRefused => "decider refused action",
            Self::DeciderOverrodeLooser => "overrode looser decider choice; kept baseline",
            Self::DeciderOverrodeInvalid => "overrode invalid decider choice; kept baseline",
            Self::DeciderDeferred => "decider deferred to deterministic rules",
            Self::FastDecisionsDisabled => "fast decisions acting is not enabled",
            Self::FastDecisionsTightened => "fast decisions tightened decision",
            Self::FastDecisionsChosen => "fast decisions selected an automated option",
            Self::FastDecisionsFallback => {
                "fast decisions unavailable; fell back to deterministic rules"
            }
            Self::NonInteractiveRefused => "non-interactive turn refused tool request",
            Self::HumanResolved => "resolved by user",
            Self::ApprovalTimeout => "approval request timed out",
            Self::TurnCancelled => "turn was cancelled before approval",
            Self::ChannelClosed => "approval channel closed before resolution",
            Self::HelpRequiresHuman => "help request requires human choice",
            Self::FailureRequiresReview => "failure requires review by default rules",
            Self::CompletionNeedsVerification => "completion requires explicit verification",
            Self::ReadOnlySummary => "auto-allowed read-only tool calls during turn",
            Self::OutsideProject => {
                "outside-project: changes go through the other project's own thread"
            }
            Self::ActionMissing => "ACTION.MISSING: no command-map entry for this program",
            Self::RememberedDecision => "answered from a decision remembered for this project",
            Self::BudgetRule => "answered by rule 'budget': the project's monthly Juice budget",
            Self::OrchestratorAllowed => "the Orchestrator allowed it: the act fits the step",
            Self::OrchestratorRefused => {
                "the Orchestrator refused it: the act does not fit the step"
            }
            Self::LlmJudgedAllowed => {
                "the rules allowed it once the Orchestrator's model named its actions"
            }
            Self::ForkRule => "workflow fork took the step its normal rule takes",
        }
    }
}

/// Structured, template-rendered decision reason.
///
/// Constructible only from closed [`ReasonCode`] templates and non-sensitive scalar or
/// known-choice parameters — never arbitrary caller, model, or tool text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionReason {
    code: ReasonCode,
    message: String,
}

impl DecisionReason {
    /// Renders a fixed plain-English template for `code`.
    pub fn new(code: ReasonCode) -> Self {
        Self {
            code,
            message: code.default_template().to_owned(),
        }
    }

    /// Action automated within `dial`.
    pub fn within_dial(dial: u8) -> Self {
        Self {
            code: ReasonCode::WithinDial,
            message: format!("automated within autonomy dial {dial}"),
        }
    }

    /// Action `level` exceeded `dial`.
    pub fn exceeds_dial(level: u8, dial: u8) -> Self {
        Self {
            code: ReasonCode::ExceedsDial,
            message: format!("level {level} exceeds dial {dial}"),
        }
    }

    /// Decider returned a known but looser choice; baseline was kept.
    pub fn overrode_looser(rejected: &ChoiceId, baseline: &ChoiceId) -> Self {
        let rejected = known_choice_token(rejected);
        let baseline = known_choice_token(baseline);
        Self {
            code: ReasonCode::DeciderOverrodeLooser,
            message: format!(
                "overrode looser decider choice '{rejected}'; kept baseline '{baseline}'"
            ),
        }
    }

    /// Decider returned an unknown or filtered choice; baseline was kept.
    pub fn overrode_invalid(baseline: &ChoiceId) -> Self {
        let baseline = known_choice_token(baseline);
        Self {
            code: ReasonCode::DeciderOverrodeInvalid,
            message: format!("overrode invalid decider choice; kept baseline '{baseline}'"),
        }
    }

    /// Human operator resolved a pending approval or acceptance gate.
    pub fn human_resolved(choice: &ChoiceId) -> Self {
        let token = known_choice_token(choice);
        Self {
            code: ReasonCode::HumanResolved,
            message: format!("resolved by user with choice '{token}'"),
        }
    }

    /// The rule `budget` answered the ask; `event_id` is the budget's own record of it.
    pub fn budget_rule(event_id: Uuid) -> Self {
        Self {
            code: ReasonCode::BudgetRule,
            message: format!("answered by rule 'budget' (budget event {event_id})"),
        }
    }

    /// The Orchestrator's answer to an agent's ask, from a closed set of plain-English reasons
    /// the agent can act on.
    pub fn orchestrator(answer: OrchestratorAnswer) -> Self {
        let (code, message) = match answer {
            OrchestratorAnswer::ScratchWrite => (
                ReasonCode::OrchestratorAllowed,
                "the Orchestrator allowed it: a scratch file in the run's temp folder fits a \
                 read-only step",
            ),
            OrchestratorAnswer::LocalRun => (
                ReasonCode::OrchestratorAllowed,
                "the Orchestrator allowed it: a local run to check the work fits a read-only step",
            ),
            OrchestratorAnswer::ProjectWrite => (
                ReasonCode::OrchestratorRefused,
                "the Orchestrator refused it: this step is read-only and may not change project \
                 files. Write scratch files under $TMPDIR instead, or leave the change to the \
                 implement step",
            ),
            OrchestratorAnswer::Judged => (
                ReasonCode::LlmJudgedAllowed,
                "the rules allowed it once the Orchestrator's model named its actions",
            ),
            OrchestratorAnswer::HostProcessList => {
                (ReasonCode::OrchestratorRefused, HOST_PROCESS_LIST_REFUSAL)
            }
            OrchestratorAnswer::GuardTriaged => (
                ReasonCode::OrchestratorRefused,
                "the Orchestrator refused it: the act is outside what this step may touch",
            ),
            OrchestratorAnswer::StepHeld => (ReasonCode::OrchestratorRefused, STEP_HELD_REFUSAL),
        };
        Self {
            code,
            message: message.to_owned(),
        }
    }

    /// The reason with the judge's model and the engine's reason added, for an ask the
    /// Orchestrator's model mapped.
    pub fn with_judge(mut self, judge: &JudgeRecord) -> Self {
        if let Some(model) = &judge.model {
            self.message = format!("{} ({model})", self.message);
        }
        if let Some(reason) = &judge.reason {
            self.message = format!("{}: {reason}", self.message);
        }
        self
    }

    /// Aggregated summary of auto-allowed read-only tool calls during a turn.
    pub fn read_only_summary(count: u32) -> Self {
        Self {
            code: ReasonCode::ReadOnlySummary,
            message: format!("auto-allowed {count} read-only tool call(s) during turn"),
        }
    }

    /// Fast decisions fell back silently to deterministic rules for a closed engine reason code.
    pub fn fast_decisions_fallback(fallback_code: &str) -> Self {
        let message = match fallback_code {
            "deadline" | "timeout" => "fast decisions timed out; fell back to deterministic rules",
            "offline" => "fast decisions unreachable; fell back to deterministic rules",
            "rate_limited" | "overloaded" => {
                "fast decisions temporarily busy; fell back to deterministic rules"
            }
            "unauthorized" => "fast decisions key rejected; fell back to deterministic rules",
            "invalid_response"
            | "choice_not_argmax"
            | "confidence_mismatch"
            | "model_mismatch"
            | "invalid_request"
            | "http_error" => "fast decisions returned an error; fell back to deterministic rules",
            "below_threshold" | "missing_threshold" | "no_candidate" => {
                "fast decisions confidence below threshold; fell back to deterministic rules"
            }
            "missing_key" | "consent_required" | "act_disabled" | "point_off" => {
                "fast decisions not active; fell back to deterministic rules"
            }
            "ledger_unavailable" => {
                "fast decisions audit log unavailable; fell back to deterministic rules"
            }
            _ => ReasonCode::FastDecisionsFallback.default_template(),
        };
        Self {
            code: ReasonCode::FastDecisionsFallback,
            message: message.to_owned(),
        }
    }

    pub const fn code(&self) -> ReasonCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for DecisionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

fn known_choice_token(id: &ChoiceId) -> &'static str {
    match id.as_str() {
        CHOICE_ALLOW_ONCE => CHOICE_ALLOW_ONCE,
        CHOICE_ALLOW_SESSION => CHOICE_ALLOW_SESSION,
        CHOICE_DENY => CHOICE_DENY,
        CHOICE_ACCEPT => CHOICE_ACCEPT,
        CHOICE_REQUEST_REVISION => CHOICE_REQUEST_REVISION,
        CHOICE_REJECT => CHOICE_REJECT,
        CHOICE_RETRY => CHOICE_RETRY,
        CHOICE_DEBUG => CHOICE_DEBUG,
        CHOICE_SWITCH_AGENT => CHOICE_SWITCH_AGENT,
        CHOICE_STOP_ESCALATE => CHOICE_STOP_ESCALATE,
        CHOICE_DONE => CHOICE_DONE,
        CHOICE_NOT_FINISHED => CHOICE_NOT_FINISHED,
        other => forks::WorkflowFork::ALL
            .iter()
            .flat_map(|f| f.choices().iter().copied())
            .find(|c| *c == other)
            .unwrap_or("option"),
    }
}

/// Stable identifier of one fixed abstract choice in a [`ChoiceSet`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChoiceId(String);

impl ChoiceId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn allow_once() -> Self {
        Self(CHOICE_ALLOW_ONCE.into())
    }

    pub fn allow_session() -> Self {
        Self(CHOICE_ALLOW_SESSION.into())
    }

    pub fn deny() -> Self {
        Self(CHOICE_DENY.into())
    }

    pub fn accept() -> Self {
        Self(CHOICE_ACCEPT.into())
    }

    pub fn request_revision() -> Self {
        Self(CHOICE_REQUEST_REVISION.into())
    }

    pub fn reject() -> Self {
        Self(CHOICE_REJECT.into())
    }

    pub fn retry() -> Self {
        Self(CHOICE_RETRY.into())
    }

    pub fn debug() -> Self {
        Self(CHOICE_DEBUG.into())
    }

    pub fn switch_agent() -> Self {
        Self(CHOICE_SWITCH_AGENT.into())
    }

    pub fn stop_escalate() -> Self {
        Self(CHOICE_STOP_ESCALATE.into())
    }

    pub fn done() -> Self {
        Self(CHOICE_DONE.into())
    }

    pub fn not_finished() -> Self {
        Self(CHOICE_NOT_FINISHED.into())
    }
}

impl From<&str> for ChoiceId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<String> for ChoiceId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl fmt::Display for ChoiceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One fixed abstract choice option inside a [`ChoiceSet`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceOption {
    pub id: ChoiceId,
    /// Abstract, non-sensitive label (never raw user or agent prose).
    pub label: String,
    /// Monotonic restrictiveness rank: higher values are strictly more restrictive.
    /// Used by [`DecisionModule`] to enforce tighten-only overrides.
    pub restrictiveness: u8,
    /// Optional autonomy level required to automate this specific choice.
    /// Options above the active dial or marked `ALWAYS_HUMAN` are filtered out before
    /// automated deciders run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_level: Option<u8>,
}

impl ChoiceOption {
    pub fn new(id: impl Into<ChoiceId>, label: impl Into<String>, restrictiveness: u8) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            restrictiveness,
            required_level: None,
        }
    }

    pub fn with_required_level(mut self, level: u8) -> Self {
        self.required_level = Some(level);
        self
    }

    pub fn legal_at_dial(&self, dial: u8) -> bool {
        self.required_level
            .is_none_or(|lvl| lvl < ALWAYS_HUMAN && lvl <= dial.min(DIAL_MAX))
    }
}

/// Closed set of abstract choices available for a [`DecisionRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceSet {
    pub kind: DecisionKind,
    pub options: Vec<ChoiceOption>,
}

impl ChoiceSet {
    /// Returns the canonical fixed choices for a [`DecisionKind`].
    ///
    /// For [`DecisionKind::HelpRequest`], use [`ChoiceSet::help_request`] to provide
    /// the abstract option IDs and labels.
    pub fn for_kind(kind: DecisionKind) -> Self {
        match kind {
            DecisionKind::ToolApproval => Self::tool_approval(),
            DecisionKind::PlanAcceptance => Self::plan_acceptance(),
            DecisionKind::ReviewAcceptance => Self::review_acceptance(),
            DecisionKind::Failure => Self::failure(),
            DecisionKind::HelpRequest => Self::help_request(Vec::new()),
            DecisionKind::Completion => Self::completion(),
            DecisionKind::PeerRequest => Self::peer_request(),
            DecisionKind::TriageSize
            | DecisionKind::FailureRecovery
            | DecisionKind::ReviewResult
            | DecisionKind::VerifyRepair
            | DecisionKind::NotificationLevel => forks::WorkflowFork::from_kind(kind)
                .map(forks::WorkflowFork::choice_set)
                .unwrap_or_else(|| Self::help_request(Vec::new())),
        }
    }

    /// Tool approval (decision 15: no "allow for this session"):
    /// `allow_once` (0) < `deny` (1, strictest).
    pub fn tool_approval() -> Self {
        Self {
            kind: DecisionKind::ToolApproval,
            options: vec![
                ChoiceOption::new(ChoiceId::allow_once(), "Allow once", 0),
                ChoiceOption::new(ChoiceId::deny(), "Deny", 1),
            ],
        }
    }

    /// Plan acceptance: `accept` (0) < `request_revision` (1).
    pub fn plan_acceptance() -> Self {
        Self {
            kind: DecisionKind::PlanAcceptance,
            options: vec![
                ChoiceOption::new(ChoiceId::accept(), "Accept plan", 0),
                ChoiceOption::new(ChoiceId::request_revision(), "Request revision", 1),
            ],
        }
    }

    /// Review acceptance: `accept` (0) < `request_revision` (1) < `reject` (2).
    pub fn review_acceptance() -> Self {
        Self {
            kind: DecisionKind::ReviewAcceptance,
            options: vec![
                ChoiceOption::new(ChoiceId::accept(), "Accept review", 0),
                ChoiceOption::new(ChoiceId::request_revision(), "Request revision", 1),
                ChoiceOption::new(ChoiceId::reject(), "Reject", 2),
            ],
        }
    }

    /// Failure handling: `retry` (0) < `debug` (1) < `switch_agent` (2) < `stop_escalate` (3).
    pub fn failure() -> Self {
        Self {
            kind: DecisionKind::Failure,
            options: vec![
                ChoiceOption::new(ChoiceId::retry(), "Retry", 0),
                ChoiceOption::new(ChoiceId::debug(), "Debug", 1),
                ChoiceOption::new(ChoiceId::switch_agent(), "Switch agent", 2),
                ChoiceOption::new(ChoiceId::stop_escalate(), "Stop and escalate", 3),
            ],
        }
    }

    /// Help request with caller-supplied option IDs and abstract labels.
    pub fn help_request(options: Vec<ChoiceOption>) -> Self {
        Self {
            kind: DecisionKind::HelpRequest,
            options,
        }
    }

    /// Completion: `done` (0) < `not_finished` (1).
    pub fn completion() -> Self {
        Self {
            kind: DecisionKind::Completion,
            options: vec![
                ChoiceOption::new(ChoiceId::done(), "Mark done", 0),
                ChoiceOption::new(ChoiceId::not_finished(), "Not finished", 1),
            ],
        }
    }

    /// Peer request: `accept` (0) < `deny` (1).
    pub fn peer_request() -> Self {
        Self {
            kind: DecisionKind::PeerRequest,
            options: vec![
                ChoiceOption::new(ChoiceId::accept(), "Accept peer request", 0),
                ChoiceOption::new(ChoiceId::deny(), "Deny peer request", 1),
            ],
        }
    }

    pub fn get(&self, id: &ChoiceId) -> Option<&ChoiceOption> {
        self.options.iter().find(|o| &o.id == id)
    }

    pub fn contains(&self, id: &ChoiceId) -> bool {
        self.get(id).is_some()
    }

    /// Options eligible for automated selection at `dial`.
    pub fn legal_for_dial(&self, dial: u8) -> Vec<&ChoiceOption> {
        self.options
            .iter()
            .filter(|o| o.legal_at_dial(dial))
            .collect()
    }

    /// True when both choices exist in this set and `candidate` is at least as restrictive
    /// as `baseline` (same rank or higher).
    pub fn is_at_least_as_restrictive(&self, candidate: &ChoiceId, baseline: &ChoiceId) -> bool {
        match (self.get(candidate), self.get(baseline)) {
            (Some(cand), Some(base)) => cand.restrictiveness >= base.restrictiveness,
            _ => false,
        }
    }
}

/// One evaluated action entry inside an [`ActionRef`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionEntry {
    /// Canonical catalog/matrix action identifier (e.g. `"tool:file_read"`, `"document-type:plan"`).
    pub action_id: String,
    /// Plain, non-sensitive action label safe for the Activity view.
    pub label: String,
    /// Required autonomy level (`0..=100`, or `ALWAYS_HUMAN` = 101).
    /// `None` means the action is unknown and must escalate.
    pub level: Option<u8>,
    /// True when an independent local scope guard (path/worktree/sandbox/command) failed.
    #[serde(default)]
    pub out_of_scope: bool,
    /// True when policy explicitly forces human review regardless of level (e.g. `Acceptor::Human`).
    #[serde(default)]
    pub force_human: bool,
    /// True when the action is refused outright without asking a human (e.g. non-interactive turn).
    #[serde(default)]
    pub refused: bool,
    /// Optional structured reason explaining why `force_human`, `out_of_scope`, or `refused` was set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_reason: Option<DecisionReason>,
    /// For the floor's refusal of Tamma's own state: which trigger fired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_root_trigger: Option<StateRootTrigger>,
    /// `out_of_scope` is set only because a read-only step runs a shell part that changes or
    /// runs something in the folder (no other scope guard failed). Such a request may be
    /// remembered, with the read-only step in its key ([`crate::approval_memory::shape_key`]).
    /// Never serialized: audits are unchanged.
    #[serde(skip)]
    pub read_only_turn: bool,
}

/// Which of the floor's state-root triggers refused a request, for the decision record. Closed
/// codes and Tamma's own names only: never a path or a word of the command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateRootTrigger {
    pub kind: StateRootTriggerKind,
    /// The state-root entry it matched.
    pub entry: StateRootEntry,
    /// The index of the shell part that matched, when one part did (a name in a heredoc body,
    /// or a path only the parts read together reach, has none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateRootTriggerKind {
    /// The text names Tamma's home variable (`TAMMA_HOME`, `TAMMA_STATE_ROOT`) or labels file.
    EnvVar,
    /// A word of the command is a path under the state root, outside the run's own folders.
    PathWord,
    /// A program the command runs, or the tool itself, opens such a path.
    OpenedPath,
}

/// A state-root entry, redacted to its kind and its name. The name is a variable or file Tamma
/// itself names, or an entry that exists in the state root (Tamma's own); for anything else it
/// is empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateRootEntry {
    /// `variable`, `labels_file`, `root` (the state root itself), `default_root` (`~/.tamma`
    /// beside another active root), `dir`, `file`, or `other`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
}

impl ActionEntry {
    pub fn known(action_id: impl Into<String>, label: impl Into<String>, level: u8) -> Self {
        Self {
            action_id: action_id.into(),
            label: label.into(),
            level: Some(level.min(ALWAYS_HUMAN)),
            out_of_scope: false,
            force_human: false,
            refused: false,
            force_reason: None,
            state_root_trigger: None,
            read_only_turn: false,
        }
    }

    pub fn unknown(action_id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            action_id: action_id.into(),
            label: label.into(),
            level: None,
            out_of_scope: false,
            force_human: false,
            refused: false,
            force_reason: None,
            state_root_trigger: None,
            read_only_turn: false,
        }
    }

    pub fn always_human(action_id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::known(action_id, label, ALWAYS_HUMAN)
    }

    /// Marks an out-of-scope entry whose only failed guard is the read-only step's.
    pub fn with_read_only_turn(mut self, read_only_turn: bool) -> Self {
        self.read_only_turn = read_only_turn;
        self
    }

    pub fn with_out_of_scope(mut self, out_of_scope: bool) -> Self {
        self.out_of_scope = out_of_scope;
        self
    }

    pub fn with_force_human(mut self, force_human: bool, reason: Option<DecisionReason>) -> Self {
        self.force_human = force_human;
        self.force_reason = reason;
        self
    }

    pub fn with_refused(mut self, refused: bool, reason: Option<DecisionReason>) -> Self {
        self.refused = refused;
        self.force_reason = reason;
        self
    }

    pub fn with_state_root_trigger(mut self, trigger: Option<StateRootTrigger>) -> Self {
        self.state_root_trigger = trigger;
        self
    }

    pub fn is_unknown(&self) -> bool {
        self.level.is_none() || self.action_id.trim().is_empty()
    }

    pub fn is_always_human(&self) -> bool {
        self.level.is_some_and(|lvl| lvl >= ALWAYS_HUMAN)
    }
}

/// Reference to one or more actions evaluated together for a single [`DecisionRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionRef {
    pub primary: ActionEntry,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional: Vec<ActionEntry>,
    /// For a shell request, each part's program, subcommand, action, level and reason (no
    /// arguments, paths, hosts or URLs). Empty for other tools.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<PartDecision>,
    /// Closed-code network target metadata for `curl`/`wget` requests (design §7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_target: Option<crate::matrix::NetTargetEvent>,
    /// The secret name the token rule found in a search's text pattern, as the shared list's
    /// entry it matched (`.env`, `id_rsa`, `.kube/config`): never the pattern.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_token: Option<String>,
}

impl ActionRef {
    pub fn single(action_id: impl Into<String>, label: impl Into<String>, level: u8) -> Self {
        Self {
            primary: ActionEntry::known(action_id, label, level),
            additional: Vec::new(),
            parts: Vec::new(),
            net_target: None,
            secret_token: None,
        }
    }

    pub fn from_entry(entry: ActionEntry) -> Self {
        Self {
            primary: entry,
            additional: Vec::new(),
            parts: Vec::new(),
            net_target: None,
            secret_token: None,
        }
    }

    pub fn unknown(action_id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            primary: ActionEntry::unknown(action_id, label),
            additional: Vec::new(),
            parts: Vec::new(),
            net_target: None,
            secret_token: None,
        }
    }

    pub fn always_human(action_id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            primary: ActionEntry::always_human(action_id, label),
            additional: Vec::new(),
            parts: Vec::new(),
            net_target: None,
            secret_token: None,
        }
    }

    /// Builds a compound action reference. An empty slice fails closed as an unknown action.
    pub fn multiple(entries: Vec<ActionEntry>) -> Self {
        let mut iter = entries.into_iter();
        match iter.next() {
            Some(primary) => Self {
                primary,
                additional: iter.collect(),
                parts: Vec::new(),
                net_target: None,
                secret_token: None,
            },
            None => Self::unknown("unknown", "Unknown action"),
        }
    }

    /// Records a shell request's parts (see [`PartDecision`]).
    pub fn with_parts(mut self, parts: Vec<PartDecision>) -> Self {
        self.parts = parts;
        self
    }

    pub fn with_additional(mut self, entry: ActionEntry) -> Self {
        self.additional.push(entry);
        self
    }

    pub fn all_entries(&self) -> impl Iterator<Item = &ActionEntry> {
        std::iter::once(&self.primary).chain(self.additional.iter())
    }

    pub fn action_count(&self) -> usize {
        1 + self.additional.len()
    }
}

/// Concrete local context that MUST stay on this device.
///
/// Never forwarded to remote fast-decision engines (Jev) and never serialized into
/// [`AuditEvent`] records.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalContext {
    pub subject_id: Option<String>,
    pub tool_name: Option<String>,
    pub payload: serde_json::Value,
    pub workspace_root: Option<String>,
    /// Optional local baseline choice hint for [`RulesDecider`].
    pub baseline_choice: Option<ChoiceId>,
    /// Optional structured reason associated with `baseline_choice`.
    pub baseline_reason: Option<DecisionReason>,
}

/// Closed action category matching the canonical catalog groups.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ActionCategory {
    PlanningAndAnalysis,
    Authoring,
    ReviewAndAcceptance,
    Docs,
    CodeRead,
    CodeWrite,
    CommandExecution,
    CiAndTest,
    SourceControlRead,
    SourceControlWrite,
    IssueTracking,
    DeployControl,
    ExternalComms,
    ModelInvocation,
    Secrets,
    PlatformAutomation,
    #[default]
    Other,
}

impl ActionCategory {
    /// Classifies a catalog group string into the closed [`ActionCategory`] enum.
    pub fn from_group(group: &str) -> Self {
        match group {
            "planning-and-analysis" => Self::PlanningAndAnalysis,
            "authoring" => Self::Authoring,
            "review-and-acceptance" => Self::ReviewAndAcceptance,
            "docs" => Self::Docs,
            "code-read" => Self::CodeRead,
            "code-write" => Self::CodeWrite,
            "command-execution" => Self::CommandExecution,
            "ci-and-test" => Self::CiAndTest,
            "source-control-read" => Self::SourceControlRead,
            "source-control-write" => Self::SourceControlWrite,
            "issue-tracking" => Self::IssueTracking,
            "deploy-control" => Self::DeployControl,
            "external-comms" => Self::ExternalComms,
            "model-invocation" => Self::ModelInvocation,
            "secrets" => Self::Secrets,
            "platform-automation" => Self::PlatformAutomation,
            _ => Self::Other,
        }
    }
}

/// Closed abstract traits describing an action without revealing concrete text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionTrait {
    ReadOnly,
    Mutating,
    Command,
    Destructive,
    Compound,
    External,
    Network,
    Secret,
    Elevated,
    Persistent,
    Unattended,
    OutOfScope,
    AlwaysHuman,
    UnknownAction,
    WorktreeScoped,
    ConfiguredCommand,
    Retryable,
    OutcomeUnknown,
}

/// Abstract counts accompanying a decision (never raw content).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionCounts {
    pub actions: u16,
    pub attempts: u16,
    pub revisions: u16,
    pub blocking_issues: u16,
    pub total_issues: u16,
    pub prior_decisions: u16,
    pub failed_checks: u16,
}

/// Strictly abstract view of a decision request — the ONLY context a remote decider
/// (such as TypeSafe Jev) may see. Contains zero concrete text, code, paths, names,
/// commands, or `when` facts (§12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbstractContext {
    pub action_id: String,
    pub category: ActionCategory,
    /// Effective level (`0..=101`): account override if present, else shipped level.
    pub level: u8,
    /// Shipped level from `action-matrix-v2.toml` (`0..=101`).
    #[serde(default)]
    pub shipped_level: u8,
    /// Whether `level` came from the shipped matrix or an account override.
    #[serde(default)]
    pub level_source: LevelSource,
    /// Where the action lands (§3 / §12).
    #[serde(default)]
    pub scope: ActionScope,
    /// Reversibility (§3 / §12).
    #[serde(default)]
    pub undo: ActionUndo,
    /// Who else the action touches (§3 / §12).
    #[serde(default)]
    pub affects: ActionAffects,
    /// Coarse cost tier (§12).
    #[serde(default)]
    pub cost: ActionCost,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub traits: BTreeSet<ActionTrait>,
    /// How the local matcher classified the action (§12).
    #[serde(default)]
    pub matched_by: MatchedBy,
    /// Count of `when` facts that fell back to worst-case (§12; never the fact names/values).
    #[serde(default)]
    pub facts_unknown: u16,
    #[serde(default)]
    pub counts: DecisionCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<StageKind>,
    /// Optional PR #113 typed abstract state for point-specific fast-decision adapters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_state: Option<DecisionState>,
    /// Closed facts of a workflow fork (#204): enums, counts and flags only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<ForkFacts>,
}

impl AbstractContext {
    pub fn new(action_id: impl Into<String>, category: ActionCategory, level: u8) -> Self {
        let action_id = action_id.into();
        let clamped = level.min(ALWAYS_HUMAN);
        if let Some(act) = shipped_matrix().resolve_action(&action_id) {
            return Self {
                action_id: act.id.clone(),
                category: if category == ActionCategory::Other {
                    act.traits.category()
                } else {
                    category
                },
                level: clamped,
                shipped_level: act.level,
                level_source: LevelSource::Shipped,
                scope: act.traits.scope,
                undo: act.traits.undo,
                affects: act.traits.affects,
                cost: act.traits.cost,
                traits: act.traits.to_action_traits(),
                matched_by: MatchedBy::Rule,
                facts_unknown: 0,
                counts: DecisionCounts {
                    actions: 1,
                    ..Default::default()
                },
                stage: None,
                decision_state: None,
                fork: None,
            };
        }
        Self {
            action_id,
            category,
            level: clamped,
            shipped_level: clamped,
            level_source: LevelSource::Shipped,
            scope: ActionScope::Unknown,
            undo: ActionUndo::None,
            affects: ActionAffects::User,
            cost: ActionCost::None,
            traits: BTreeSet::new(),
            matched_by: MatchedBy::Rule,
            facts_unknown: 0,
            counts: DecisionCounts {
                actions: 1,
                ..Default::default()
            },
            stage: None,
            decision_state: None,
            fork: None,
        }
    }

    /// Builds a §12 [`AbstractContext`] directly from a v2 [`Classification`].
    pub fn from_classification(cls: &Classification) -> Self {
        Self {
            action_id: cls.action_id.clone(),
            category: cls.category,
            level: cls.level.min(ALWAYS_HUMAN),
            shipped_level: cls.shipped_level.min(ALWAYS_HUMAN),
            level_source: cls.level_source,
            scope: cls.scope,
            undo: cls.undo,
            affects: cls.affects,
            cost: cls.cost,
            traits: cls.traits.clone(),
            matched_by: cls.matched_by,
            facts_unknown: cls.facts_unknown,
            counts: DecisionCounts {
                actions: cls.parts.max(1),
                ..Default::default()
            },
            stage: None,
            decision_state: None,
            fork: None,
        }
    }

    /// Builds a §12 [`AbstractContext`] directly from a shipped [`MatrixAction`].
    pub fn from_matrix_action(
        action: &MatrixAction,
        effective_level: u8,
        level_source: LevelSource,
    ) -> Self {
        let mut traits = action.traits.to_action_traits();
        if effective_level >= ALWAYS_HUMAN {
            traits.insert(ActionTrait::AlwaysHuman);
        }
        if matches!(action.traits.scope, ActionScope::Run | ActionScope::Project) {
            traits.insert(ActionTrait::WorktreeScoped);
        }
        Self {
            action_id: action.id.clone(),
            category: action.traits.category(),
            level: effective_level.min(ALWAYS_HUMAN),
            shipped_level: action.level,
            level_source,
            scope: action.traits.scope,
            undo: action.traits.undo,
            affects: action.traits.affects,
            cost: action.traits.cost,
            traits,
            matched_by: MatchedBy::Rule,
            facts_unknown: 0,
            counts: DecisionCounts {
                actions: 1,
                ..Default::default()
            },
            stage: None,
            decision_state: None,
            fork: None,
        }
    }
}

/// Input to [`DecisionModule::decide`].
#[derive(Debug, Clone)]
pub struct DecisionRequest {
    pub project_id: String,
    pub run_id: String,
    pub kind: DecisionKind,
    pub action: ActionRef,
    /// Stays strictly local; never emitted in audit events or sent to remote deciders.
    pub concrete: LocalContext,
    /// Strictly abstract projection safe for remote fast-decision engines (Jev).
    pub abstract_view: AbstractContext,
    pub choices: ChoiceSet,
}

/// Final governed outcome returned by [`DecisionModule::decide`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    /// Explicit disposition separating `Proceed`, `Escalate`, and `Refuse`.
    pub outcome: DecisionOutcome,
    /// Convenience mirror of `outcome == DecisionOutcome::Escalate`.
    pub escalate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<ChoiceId>,
    pub reason: DecisionReason,
    pub decider: DeciderKind,
    pub action_id: String,
    pub level: u8,
    pub dial: u8,
    pub audit_id: String,
}

impl Decision {
    pub const fn is_proceed(&self) -> bool {
        matches!(self.outcome, DecisionOutcome::Proceed)
    }

    pub const fn is_refused(&self) -> bool {
        matches!(self.outcome, DecisionOutcome::Refuse)
    }
}

/// One planned step evaluated by [`DecisionModule::forecast_plan`].
#[derive(Debug, Clone)]
pub struct PlannedAction {
    /// Plain-English step label reported when forecasting pauses (e.g. `"Accept plan"`).
    pub step: String,
    /// Decision request evaluated in preview mode (rules-only, zero audit, zero remote calls).
    pub request: DecisionRequest,
}

impl PlannedAction {
    pub fn new(step: impl Into<String>, request: DecisionRequest) -> Self {
        Self {
            step: step.into(),
            request,
        }
    }

    /// Convenience builder constructing a previewable [`PlannedAction`] from an [`ActionRef`].
    pub fn from_action(step: impl Into<String>, kind: DecisionKind, action: ActionRef) -> Self {
        let level = action.primary.level.unwrap_or(ALWAYS_HUMAN);
        let action_id = action.primary.action_id.clone();
        let mut abstract_view = AbstractContext::new(action_id, ActionCategory::Other, level);
        abstract_view.counts.actions = u16::try_from(action.action_count()).unwrap_or(u16::MAX);
        Self {
            step: step.into(),
            request: DecisionRequest {
                project_id: String::new(),
                run_id: String::new(),
                kind,
                action,
                concrete: LocalContext::default(),
                abstract_view,
                choices: ChoiceSet::for_kind(kind),
            },
        }
    }

    /// Convenience builder constructing a previewable [`PlannedAction`] from one [`ActionEntry`].
    pub fn from_entry(step: impl Into<String>, kind: DecisionKind, entry: ActionEntry) -> Self {
        Self::from_action(step, kind, ActionRef::from_entry(entry))
    }
}

/// High-level automation forecast for a planned sequence of actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanVerdict {
    /// Every planned step can proceed automatically at the current dial.
    FullyAutomatic,
    /// Work can start automatically and will pause for human input at later steps.
    AutomaticWithPauses,
    /// The first step (or every step) requires human input before work can start.
    NeedsYouFirst,
}

/// One planned step that would pause (escalate or refuse) under deterministic rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedPause {
    /// Zero-based index of the step in the planned list.
    pub index: usize,
    /// Plain-English step label.
    pub step: String,
    pub action_id: String,
    pub level: u8,
    pub outcome: DecisionOutcome,
    pub reason: DecisionReason,
}

/// Forecast returned by [`DecisionModule::forecast_plan`] (rules-only, zero audit events,
/// zero remote decider calls).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanForecast {
    pub verdict: PlanVerdict,
    pub dial: u8,
    /// Steps that would pause, in planned order. Empty iff `verdict == PlanVerdict::FullyAutomatic`.
    pub pauses: Vec<PlannedPause>,
    /// One preview [`Decision`] per planned action, in order.
    pub decisions: Vec<Decision>,
}

impl PlanForecast {
    /// Plain-English forecast summary:
    /// - `"Fully automatic"`
    /// - `"Automatic with pauses at: <step 1>, <step 2>"`
    /// - `"Needs you first"`
    pub fn summary(&self) -> String {
        match self.verdict {
            PlanVerdict::FullyAutomatic => "Fully automatic".to_owned(),
            PlanVerdict::AutomaticWithPauses => {
                let steps: Vec<&str> = self.pauses.iter().map(|p| p.step.as_str()).collect();
                format!("Automatic with pauses at: {}", steps.join(", "))
            }
            PlanVerdict::NeedsYouFirst => "Needs you first".to_owned(),
        }
    }

    /// Plain-English labels of every step that would pause, in planned order.
    pub fn pause_steps(&self) -> Vec<&str> {
        self.pauses.iter().map(|p| p.step.as_str()).collect()
    }
}

/// The Orchestrator's refusal of a list of every process on the machine (`ps`), as the agent
/// reads it: how to check its own server instead. The sandbox blocks `/bin/ps`, so an allow
/// would only fail (supervisor's ruling).
pub const HOST_PROCESS_LIST_REFUSAL: &str = "the Orchestrator refused it: a list of every \
     process on the machine is outside this step's sandbox, and the sandbox blocks ps. To see \
     whether your server is up, check your server by requesting its port, e.g. curl \
     localhost:<port>, or use the pid your own command started";

/// The Orchestrator's refusal of a workflow step's ask that would otherwise have gone to a
/// person ([`OrchestratorAnswer::StepHeld`]), as the agent reads it: what to do instead.
pub const STEP_HELD_REFUSAL: &str = "the Orchestrator refused it: a workflow step's tool \
     calls are never put to the person. Do the work another way that stays within this step's \
     scope (the project checkout, and scratch files under $TMPDIR), or, if the step cannot be \
     finished without it, stop and report the blocker back to the Orchestrator in your final \
     message: what you needed to run, and why. The Orchestrator decides whether to ask the \
     person in the main chat";

/// What a workflow step's agent reads when the person refused its held command in the main
/// chat ([`Routing::in_main_chat`]). A refusal is no step failure: the agent goes on.
pub const MAIN_CHAT_REFUSAL: &str = "the person refused this command in the main chat. Do not \
     run it again: their answer is kept for this exact command. Do the work another way that \
     stays within this step's scope, or, if the step cannot be finished without it, stop and \
     report the blocker back to the Orchestrator in your final message";

/// What a workflow step's agent reads when the Orchestrator refused its held command while the
/// question waits for the person in the main chat: the Orchestrator may refuse a step's
/// command, never allow it. Nothing is remembered, and the question stays with the person.
pub const MAIN_CHAT_ORCHESTRATOR_REFUSAL: &str = "the Orchestrator refused this command for \
     now; it was not run, and nothing is remembered for it. The question stays with the person \
     in the main chat. Do the work another way that stays within this step's scope, or, if the \
     step cannot be finished without it, stop and report the blocker back to the Orchestrator \
     in your final message";

/// What a workflow step's agent reads when its held command waited in the main chat for as
/// long as the step's bound allows and the person has not answered yet. The question stays
/// with the person; their answer is kept and answers the next try of this exact command.
pub const MAIN_CHAT_WAITING: &str = "the person has not answered yet: this command waits for \
     them in the main chat. Their answer is kept, and your next try of this exact command is \
     answered from it. Go on with other work in this step; if the step cannot go on without \
     it, stop and report back to the Orchestrator that it waits on the person's answer";

/// What the Orchestrator answered when it answered an agent's ask itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestratorAnswer {
    /// Allowed: a write into the run's own temp folder.
    ScratchWrite,
    /// Allowed: a local run (tests, a script, a check) that changes no project file.
    LocalRun,
    /// Refused: a read-only step tried to change project files.
    ProjectWrite,
    /// Allowed: the rules could not read it all; the Orchestrator's model named its actions
    /// and the engine classed each within the dial.
    Judged,
    /// Refused by rule: a list of every process on the machine (`ps`), above the dial only for
    /// that. The agent is told how to check its own server instead
    /// ([`HOST_PROCESS_LIST_REFUSAL`]).
    HostProcessList,
    /// Refused: a soft scope guard below the dial held the call, and the Orchestrator's model
    /// refused it with guidance for the agent ([`RouteRule::GuardTriage`]).
    GuardTriaged,
    /// Refused: a workflow step's ask that would otherwise have gone to a person (above the
    /// dial, always-ask, a guard that names the person, the agent's own question, or anything
    /// the Orchestrator's model could not clear). No agent's tool approval reaches a person
    /// from a workflow step (owner's rule, v0.1.61): the agent stays within its step's scope or
    /// reports the blocker back to the Orchestrator, which decides whether to ask the person
    /// in the main chat ([`STEP_HELD_REFUSAL`]).
    StepHeld,
}

impl OrchestratorAnswer {
    /// Whether the Orchestrator lets the call run with this answer; otherwise it refuses it.
    pub const fn allows(self) -> bool {
        match self {
            Self::ScratchWrite | Self::LocalRun | Self::Judged => true,
            Self::ProjectWrite | Self::HostProcessList | Self::GuardTriaged | Self::StepHeld => {
                false
            }
        }
    }
}

/// The rule that bound the Orchestrator's routing of an agent's ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteRule {
    /// At or below the dial, a read-only step's guard fired: the Orchestrator answers.
    ReadOnlyStep,
    /// Above the dial: the person answers.
    AboveDial,
    /// An always-ask action (level 101), an unknown action or a program the command map does
    /// not know: the person answers.
    AlwaysAsk,
    /// At or below the dial, a guard other than the read-only step fired (a changed project
    /// check, a policy that names the person, a revision or folder the run does not own): the
    /// person answers. The model is not asked: these are policy and scope guards.
    GuardNeedsPerson,
    /// The rules escalated it only because they could not read it (a file written then read or
    /// run, a structural disqualifier, an unknown action or command): the Orchestrator's model
    /// names its actions, and the engine decides by their levels. Anything it cannot clear
    /// goes to the person.
    Unclear,
    /// The agent's own question (`agent.ask.person`: Claude's AskUserQuestion). Not a risk
    /// the rules weigh, nor one a model judged, and the model is not asked. The owner's rule:
    /// the agent asks the Orchestrator, which decides whether a person is needed and asks in
    /// the main chat (a follow-up); until then, the person answers (supervisor's ruling).
    AgentQuestion,
    /// Above the dial only for a list of every process on the machine (`ps`, `fs.read.outside`):
    /// the Orchestrator refuses it by rule, with how to check the agent's own server instead,
    /// and the person is never asked (supervisor's ruling: the sandbox blocks `/bin/ps`).
    HostProcessList,
    /// At or below the dial, only a soft scope guard held the call (a folder outside the
    /// checkout, a revision the run does not own, no checkout, a shell Tamma cannot split, a
    /// read-only step's guard the rules could not answer). The
    /// Orchestrator's model either refuses it with guidance for the agent or passes it to the
    /// person ([`RouteRule::GuardNeedsPerson`]); it can never allow it. Policy and hard guards
    /// (a managed rule, the access floor, the spend limit, extra grants, a changed check, a
    /// protected dependency, a change of user) never come here.
    GuardTriage,
}

/// Who answers an agent's ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteTo {
    Orchestrator,
    Person,
    /// The Orchestrator's model maps it ([`RouteRule::Unclear`]), or triages a soft guard
    /// ([`RouteRule::GuardTriage`]). [`Routing::judge`] records how that went, and the routing
    /// then names who answered.
    Judge,
}

/// How an unclear ask went through the Orchestrator's model. The model never grants anything
/// itself: it names the actions the call performs, from the action map, and the engine decides
/// by their levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JudgeOutcome {
    /// The model mapped every unread part, and the engine classed every action it named, and
    /// every path and host it touches, within the dial: the act runs.
    Allowed,
    /// The engine classed a named action, path or host above the dial, always-ask, or out of
    /// the step's scope: the person answers. (A command in the call the engine reads above the
    /// dial itself never reaches the model: the router sends it to the person as always-ask.)
    Escalated,
    /// The model could not map the call to named actions, or its list did not cover the call
    /// (a part or a path or host left out, an action the map does not have): the person answers.
    Unmapped,
    /// A reply that was not the structured action list: the person answers.
    Unreadable,
    /// No reply before the deadline: the person answers.
    TimedOut,
    /// The model turn failed (no account, out of usage, an error): the person answers.
    Failed,
    /// No judge is attached (no provider account): the person answers.
    Unavailable,
    /// As many judge turns as Tamma allows at once are already running: the person answers.
    Busy,
    /// The call holds a value nobody can see before it runs (`bash -c $X`, a substitution the
    /// engine cannot bound): the model is not asked, and the person answers.
    UnseeableValue,
    /// The tool input is too large to show the model whole: the person answers.
    TooLarge,
    /// The tool input holds a secret or hidden (control or direction) characters, so the
    /// model would not see what runs: the person answers.
    Withheld,
    /// A soft guard's ask ([`RouteRule::GuardTriage`]) the model refused, with guidance for the
    /// agent: the call does not run, and no person is asked. The model is never offered an
    /// allow.
    Denied,
}

/// One path or host a named action touches, and the action and level the engine classed it at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JudgedTarget {
    /// `path` or `host`.
    pub kind: String,
    /// The path or host as the model wrote it, with any secret redacted.
    pub target: String,
    pub action: String,
    pub level: u8,
    /// Whether the engine runs this target at the turn's dial and step.
    pub allowed: bool,
}

/// One action the model named for a part of the call, as the engine classed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JudgedAction {
    /// The unread part it maps, counted from 1 as the prompt listed them.
    pub part: u16,
    /// The action map's id for the named action.
    pub action: String,
    /// The engine's level for that action.
    pub level: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<JudgedTarget>,
}

/// The Orchestrator's model's mapping of one unclear ask, and the engine's decision on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JudgeRecord {
    pub outcome: JudgeOutcome,
    /// The model that answered, when the reply named it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The engine's reason for the outcome, in its own words (never the model's text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The actions the model named, as the engine classed them. Never remembered: the same
    /// ask is mapped again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<JudgedAction>,
    /// How long the asking turn waited on the judge: the LLM path's delay, kept apart from the
    /// rules' own (which decide within milliseconds and record none).
    pub delay_ms: u64,
    /// For a soft guard's ask the model refused ([`JudgeOutcome::Denied`]): its guidance to the
    /// agent, checked (one line, bounded, no secret or hidden characters). Sent to the agent
    /// with the refusal; never written to the audit, which holds only the engine's words.
    #[serde(skip)]
    pub guidance: Option<String>,
}

/// Which agent and step asked: role names and ids only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskedBy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
}

/// The Orchestrator's routing of one agent ask: who answers, the rule that bound it, and the
/// guard (the rules' own reason code) that made the request an ask.
///
/// Every ask records why it asked: a `kind` ([`RouteKind`]) for the kinds the router tells
/// apart by what an ask is, or else its `rule` (`above_dial`, `guard_needs_person`,
/// `read_only_step`, `host_process_list`, `guard_triage`), never both and never neither.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Routing {
    pub to: RouteTo,
    pub rule: RouteRule,
    pub guard: ReasonCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<OrchestratorAnswer>,
    #[serde(default)]
    pub asked_by: AskedBy,
    /// For an unclear ask: how the Orchestrator's model judged it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge: Option<JudgeRecord>,
    /// What kind of ask it was, when it is one of the kinds the router tells apart by kind
    /// rather than by level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<RouteKind>,
    /// A workflow step's command the rules held, put to the person in the main chat by the
    /// Orchestrator (never a card in the agent's chat): the step's call waits for the person's
    /// answer there, which is remembered for the command's exact key
    /// ([`crate::approval_memory::shape_key`]). Only a command that may be remembered is put.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_main_chat: bool,
}

/// The kind of an ask the router tells apart by what it is, not by its level (supervisor's
/// ruling on opaque values). `unknown` and `shell.opaque` stay at 101, which only means the
/// dial can never allow them on their own; which way they go is set by their kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteKind {
    /// A known always-ask action (a secrets read, an outside write, ...): the person answers,
    /// and the model is not asked.
    AlwaysAsk,
    /// Something the rules could not read (`shell.opaque`, `unknown`, an unknown tool, a file
    /// written then run): the Orchestrator's model names its actions, and the engine decides on
    /// them by levels.
    Unclear,
    /// A value nobody can see before it runs (`bash -c $X`): the person answers, with no model
    /// call.
    UnseeableValue,
    /// The agent's own question to the person ([`RouteRule::AgentQuestion`]): neither unclear
    /// nor always-ask.
    AgentQuestion,
}

/// The accepted delay for an approval that needs no person: 10 ms (owner, 2026-12-07; 100 ms
/// from 2026-12-06). An audit of an automatic answer carries `delayMs`, from the request
/// reaching the turn to the answer; one over this says `slow_auto_approval`.
pub const AUTO_APPROVAL_BUDGET_MS: u64 = 10;

/// Structured audit event emitted under [`DECISION_MADE_EVENT`] for every governed decision,
/// human resolution, or aggregated read-only summary (feeds the future Activity view).
///
/// Never contains concrete text from [`LocalContext`] beyond the plain `action_label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub audit_id: String,
    pub event_type: String,
    pub project_id: String,
    pub run_id: String,
    pub kind: DecisionKind,
    pub action_id: String,
    pub action_label: String,
    pub level: u8,
    pub dial: u8,
    pub outcome: DecisionOutcome,
    pub escalate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<ChoiceId>,
    pub reason: DecisionReason,
    pub decider: DeciderKind,
    /// Number of aggregated occurrences (defaults to `1`; >1 for per-turn read-only summaries).
    #[serde(default = "default_count")]
    pub count: u32,
    /// What the deciding action is: app, verb and where, scope and cost, and the shell parts.
    /// `None` for an action the matrix does not list (`tool:…`, `unknown`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<ActionShape>,
    /// Closed-code network target metadata for `curl`/`wget` requests (design §7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_target: Option<crate::matrix::NetTargetEvent>,
    /// For the floor's refusal of Tamma's own state: which trigger fired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_root_trigger: Option<StateRootTrigger>,
    /// The remembered decision that answered this request, by its stable id
    /// ([`crate::approval_memory`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remembered: Option<crate::approval_memory::Remembered>,
    /// The entry a person's "Always …" answer stored for the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remembered_as: Option<String>,
    /// Why a request a remembered decision answered would have asked (the gate's closed ask
    /// code, such as `dial` or `read_only_step`), kept beside `remembered_decision`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_reason: Option<String>,
    /// The secret name that made a search's text pattern a place (see
    /// [`ActionRef::secret_token`]): the shared list's entry, never the pattern.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_token: Option<String>,
    /// For an agent's ask the Orchestrator routed: who answers, the rule and the guard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<Routing>,
}

/// The reason an automatic answer over [`AUTO_APPROVAL_BUDGET_MS`] carries (`delayReason`).
pub const SLOW_AUTO_APPROVAL: &str = "slow_auto_approval";

fn default_count() -> u32 {
    1
}

/// What an action is, as an approval event and the Activity view show it: the app, each verb
/// with where it lands, scope, cost, and for a shell request its parts. Ids, levels and
/// program words only: never a path, host or URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionShape {
    pub app: String,
    pub verb: Vec<ActionVerb>,
    #[serde(rename = "where")]
    pub where_: Vec<ActionWhere>,
    pub scope: ActionScope,
    pub cost: ActionCost,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<PartDecision>,
}

impl ActionShape {
    /// The shape of a shipped action, with the request's shell parts. `unknown` is no
    /// shipped action, but a shell request decided as `unknown` still carries the part that
    /// made it so (`<size>`, `<syntax>`, `<unread>`): the event keeps it, so the command that
    /// needs a map entry or a parser fix can be named.
    pub fn for_action(action_id: &str, parts: &[PartDecision]) -> Option<Self> {
        if action_id == "unknown" && !parts.is_empty() {
            return Some(Self {
                app: "unknown".to_owned(),
                verb: Vec::new(),
                where_: Vec::new(),
                scope: ActionScope::Unknown,
                cost: ActionCost::None,
                parts: parts.to_vec(),
            });
        }
        let action = shipped_matrix().action_by_id(action_id)?;
        Some(Self {
            app: action.app.clone(),
            verb: action.verb.clone(),
            where_: action.where_.clone(),
            scope: action.traits.scope,
            cost: action.traits.cost,
            parts: parts.to_vec(),
        })
    }

    /// `git · read · remote (git.fetch, 25)`; several verbs are joined with ` + `.
    pub fn display(&self, action_id: &str, level: u8) -> String {
        let pairs: Vec<String> = self
            .verb
            .iter()
            .zip(&self.where_)
            .map(|(v, w)| format!("{} · {}", v.as_str(), w.as_str()))
            .collect();
        if pairs.is_empty() {
            format!("{} ({action_id}, {level})", self.app)
        } else {
            format!(
                "{} · {} ({action_id}, {level})",
                self.app,
                pairs.join(" + ")
            )
        }
    }
}

impl AuditEvent {
    /// Builds an audit event for a human resolution (`DeciderKind::User`).
    #[allow(clippy::too_many_arguments)]
    pub fn human_resolution(
        project_id: impl Into<String>,
        run_id: impl Into<String>,
        kind: DecisionKind,
        action_id: impl Into<String>,
        action_label: impl Into<String>,
        level: u8,
        dial: u8,
        outcome: DecisionOutcome,
        choice: ChoiceId,
    ) -> Self {
        let reason = DecisionReason::human_resolved(&choice);
        Self {
            audit_id: Uuid::now_v7().to_string(),
            event_type: DECISION_MADE_EVENT.to_owned(),
            project_id: project_id.into(),
            run_id: run_id.into(),
            kind,
            action_id: action_id.into(),
            action_label: action_label.into(),
            level,
            dial: dial.min(DIAL_MAX),
            outcome,
            escalate: outcome == DecisionOutcome::Escalate,
            choice: Some(choice),
            shape: None,
            net_target: None,
            state_root_trigger: None,
            secret_token: None,
            routing: None,
            reason,
            decider: DeciderKind::User,
            count: 1,
            remembered: None,
            remembered_as: None,
            ask_reason: None,
        }
    }

    /// The rules answered `ask` with the rule `budget`: the same action, now allowed once, with
    /// decider `rules` and the budget event that records the answer.
    pub fn budget_resolution(ask: &AuditEvent, event_id: Uuid) -> Self {
        Self {
            audit_id: Uuid::now_v7().to_string(),
            event_type: DECISION_MADE_EVENT.to_owned(),
            project_id: ask.project_id.clone(),
            run_id: ask.run_id.clone(),
            kind: ask.kind,
            action_id: ask.action_id.clone(),
            action_label: ask.action_label.clone(),
            level: ask.level,
            dial: ask.dial,
            outcome: DecisionOutcome::Proceed,
            escalate: false,
            choice: Some(ChoiceId::allow_once()),
            shape: ask.shape.clone(),
            net_target: None,
            state_root_trigger: None,
            secret_token: None,
            routing: None,
            reason: DecisionReason::budget_rule(event_id),
            decider: DeciderKind::Rules,
            count: 1,
            remembered: None,
            remembered_as: None,
            ask_reason: None,
        }
    }

    /// Builds one aggregated summary audit event for auto-allowed read-only tool calls in a turn.
    #[allow(clippy::too_many_arguments)]
    pub fn read_only_summary(
        project_id: impl Into<String>,
        run_id: impl Into<String>,
        action_id: impl Into<String>,
        action_label: impl Into<String>,
        level: u8,
        dial: u8,
        count: u32,
    ) -> Self {
        Self {
            audit_id: Uuid::now_v7().to_string(),
            event_type: DECISION_MADE_EVENT.to_owned(),
            project_id: project_id.into(),
            run_id: run_id.into(),
            kind: DecisionKind::ToolApproval,
            action_id: action_id.into(),
            action_label: action_label.into(),
            level,
            dial: dial.min(DIAL_MAX),
            outcome: DecisionOutcome::Proceed,
            escalate: false,
            choice: Some(ChoiceId::allow_once()),
            reason: DecisionReason::read_only_summary(count),
            decider: DeciderKind::Rules,
            count,
            remembered: None,
            remembered_as: None,
            ask_reason: None,
            shape: None,
            net_target: None,
            state_root_trigger: None,
            secret_token: None,
            routing: None,
        }
    }

    /// Records what the action is (see [`ActionShape`]).
    pub fn with_shape(mut self, shape: Option<ActionShape>) -> Self {
        self.shape = shape;
        self
    }

    /// Overrides the recorded decider on this audit event (e.g. for aggregated read-only summaries).
    pub const fn with_decider(mut self, decider: DeciderKind) -> Self {
        self.decider = decider;
        self
    }

    /// Serializes into a merge-patch-safe JSON payload (no `null` fields) for DCB storage.
    pub fn to_payload(&self) -> serde_json::Value {
        let mut obj = serde_json::json!({
            "auditId": self.audit_id,
            "runId": self.run_id,
            "decisionKind": self.kind,
            "actionId": self.action_id,
            "actionLabel": self.action_label,
            "level": self.level,
            "dial": self.dial,
            "outcome": self.outcome,
            "escalate": self.escalate,
            "reasonCode": self.reason.code(),
            "reason": self.reason.message(),
            "decider": self.decider,
            "count": self.count,
        });
        if !self.project_id.is_empty() {
            obj["projectId"] = serde_json::Value::String(self.project_id.clone());
        }
        if let Some(choice) = &self.choice {
            obj["choice"] = serde_json::Value::String(choice.as_str().to_owned());
        }
        if let Some(shape) = &self.shape {
            if let Ok(v) = serde_json::to_value(shape) {
                obj["shape"] = v;
            }
            obj["display"] = serde_json::Value::String(shape.display(&self.action_id, self.level));
        }
        if let Some(net_target) = &self.net_target {
            if let Ok(v) = serde_json::to_value(net_target) {
                obj["net_target"] = v;
            }
        }
        if let Some(trigger) = &self.state_root_trigger {
            if let Ok(v) = serde_json::to_value(trigger) {
                obj["state_root_trigger"] = v;
            }
        }
        if let Some(r) = &self.remembered {
            obj["remembered"] = serde_json::json!({
                "entryId": r.entry_id,
                "decision": r.decision.as_str(),
                "source": r.source.as_str(),
            });
        }
        if let Some(id) = &self.remembered_as {
            obj["rememberedAs"] = serde_json::Value::String(id.clone());
        }
        if let Some(code) = &self.ask_reason {
            obj["askReason"] = serde_json::Value::String(code.clone());
        }
        if let Some(token) = &self.secret_token {
            obj["secretToken"] = serde_json::Value::String(token.clone());
        }
        if let Some(routing) = &self.routing {
            if let Ok(v) = serde_json::to_value(routing) {
                obj["routing"] = v;
            }
            obj["guard"] = serde_json::to_value(routing.guard).unwrap_or_default();
        }
        obj
    }
}

/// Receives one [`AuditEvent`] for every call to [`DecisionModule::decide`].
pub trait AuditSink: Debug + Send + Sync {
    fn emit(&self, event: &AuditEvent);
}

/// Audit sink that drops all events (for pure inline checks or callers emitting in a transaction).
#[derive(Debug, Default)]
pub struct NoopAuditSink;

impl AuditSink for NoopAuditSink {
    fn emit(&self, _event: &AuditEvent) {}
}

/// Thread-safe in-memory sink collecting emitted [`AuditEvent`]s (useful for tests and inspection).
#[derive(Debug, Default)]
pub struct CollectingAuditSink {
    events: Mutex<Vec<AuditEvent>>,
}

impl CollectingAuditSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> Vec<AuditEvent> {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl AuditSink for CollectingAuditSink {
    fn emit(&self, event: &AuditEvent) {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(event.clone());
    }
}

/// Closure-backed [`AuditSink`] adapter.
pub struct FnAuditSink<F>(pub F);

impl<F> Debug for FnAuditSink<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FnAuditSink(..)")
    }
}

impl<F> AuditSink for FnAuditSink<F>
where
    F: Fn(&AuditEvent) + Send + Sync,
{
    fn emit(&self, event: &AuditEvent) {
        (self.0)(event);
    }
}

#[cfg(test)]
#[path = "../../tests/unit/audit_sink.rs"]
mod audit_sink;

#[cfg(test)]
mod routing_tests {
    use super::*;

    /// `routing.kind` is written as recorded (the router sets it; an ask reason carries none),
    /// with the judge's record, and a written routing reads back the same.
    #[test]
    fn a_routing_is_written_with_its_kind_and_reads_back() {
        for (rule, kind) in [
            (RouteRule::ReadOnlyStep, None),
            (RouteRule::AboveDial, None),
            (RouteRule::GuardNeedsPerson, None),
            (RouteRule::AlwaysAsk, Some(RouteKind::AlwaysAsk)),
            (RouteRule::Unclear, Some(RouteKind::Unclear)),
            (RouteRule::Unclear, Some(RouteKind::UnseeableValue)),
            (RouteRule::AgentQuestion, Some(RouteKind::AgentQuestion)),
            (RouteRule::HostProcessList, None),
            (RouteRule::GuardTriage, None),
        ] {
            let routing = Routing {
                to: RouteTo::Person,
                rule,
                guard: ReasonCode::AlwaysHuman,
                answer: None,
                asked_by: AskedBy::default(),
                judge: None,
                kind,
                in_main_chat: false,
            };
            let written = serde_json::to_value(&routing).unwrap();
            assert_eq!(
                written.get("kind").cloned(),
                kind.map(|k| serde_json::to_value(k).unwrap()),
                "{written}"
            );
            assert_eq!(written["rule"], serde_json::to_value(rule).unwrap());
            assert!(written.get("answer").is_none(), "{written}");
            let read: Routing = serde_json::from_value(written).unwrap();
            assert_eq!(read, routing);
        }
    }
}
