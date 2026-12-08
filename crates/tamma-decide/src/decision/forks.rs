//! Workflow forks as Jev Choices (#204).
//!
//! At a workflow fork the caller lists only the steps its hard caps allow, names the step its
//! normal rule would take, and describes the run in closed, text-free [`ForkFacts`]. The fork
//! then goes through the shared [`DecisionModule`] with the configured [`Decider`] (TypeSafe
//! Jev through [`super::JevDecider`]), which sees only the abstract view and the allowed choice
//! ids:
//!
//! * Jev may pick only an allowed step: anything else is overridden to the rule's step.
//! * A step that asks a person ranks above every automated step, so a rule that asks a person
//!   is never turned into automation.
//! * A timeout, an unavailable Jev, low confidence or a failed response check defer to the
//!   rule's step. When Jev confidently says none of the steps fits, the fork asks a person if
//!   that is an allowed step, and otherwise keeps the rule's step.
//! * With one allowed step there is nothing to choose: the rule's step is taken without
//!   calling Jev.
//!
//! The emitted [`AuditEvent`] (`DECISION.AUDIT.MADE`) carries ids and closed codes only.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::state::{FailureClass, NotificationClass, ReviewVerdict, StageKind};

use super::{
    AbstractContext, ActionCategory, ActionRef, ActionTrait, AuditEvent, ChoiceId, ChoiceOption,
    ChoiceSet, Decider, DeciderKind, Decision, DecisionCounts, DecisionKind, DecisionModule,
    DecisionOutcome, DecisionReason, DecisionRequest, LocalContext, NoopAuditSink, RulesDecider,
    CHOICE_RETRY, DIAL_MIN,
};

/// Size after triage.
pub const CHOICE_SMALL: &str = "small";
pub const CHOICE_MEDIUM: &str = "medium";
pub const CHOICE_LARGE: &str = "large";
pub const CHOICE_SPLIT: &str = "split";
/// Recovery after a failure (`retry` is [`CHOICE_RETRY`]).
pub const CHOICE_REPAIR: &str = "repair";
pub const CHOICE_REPLAN: &str = "replan";
/// Ask a person: recovery and review forks.
pub const CHOICE_ASK_PERSON: &str = "ask_person";
/// Review result.
pub const CHOICE_FIX: &str = "fix";
pub const CHOICE_ANSWER: &str = "answer";
pub const CHOICE_DECLINE: &str = "decline";
/// Verify ⇄ repair loop.
pub const CHOICE_ONCE_MORE: &str = "once_more";
pub const CHOICE_STOP_AND_ASK: &str = "stop_and_ask";
/// Notification level.
pub const CHOICE_QUIET: &str = "quiet";
pub const CHOICE_NORMAL: &str = "normal";
pub const CHOICE_URGENT: &str = "urgent";

/// One workflow fork (#204).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowFork {
    /// Size after triage: small / medium / large / split.
    TriageSize,
    /// Recovery after a failure: retry / repair / replan / ask a person.
    FailureRecovery,
    /// Review result: fix / answer / decline / ask a person.
    ReviewResult,
    /// Verify ⇄ repair loop: once more / stop and ask.
    VerifyRepair,
    /// Notifications: whether to notify, and at what level.
    Notification,
}

impl WorkflowFork {
    pub const ALL: [WorkflowFork; 5] = [
        Self::TriageSize,
        Self::FailureRecovery,
        Self::ReviewResult,
        Self::VerifyRepair,
        Self::Notification,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TriageSize => "triage_size",
            Self::FailureRecovery => "failure_recovery",
            Self::ReviewResult => "review_result",
            Self::VerifyRepair => "verify_repair",
            Self::Notification => "notification",
        }
    }

    /// The decision kind this fork is governed as.
    pub const fn kind(self) -> DecisionKind {
        match self {
            Self::TriageSize => DecisionKind::TriageSize,
            Self::FailureRecovery => DecisionKind::FailureRecovery,
            Self::ReviewResult => DecisionKind::ReviewResult,
            Self::VerifyRepair => DecisionKind::VerifyRepair,
            Self::Notification => DecisionKind::NotificationLevel,
        }
    }

    /// The fork for a decision kind, if it is one.
    pub const fn from_kind(kind: DecisionKind) -> Option<Self> {
        match kind {
            DecisionKind::TriageSize => Some(Self::TriageSize),
            DecisionKind::FailureRecovery => Some(Self::FailureRecovery),
            DecisionKind::ReviewResult => Some(Self::ReviewResult),
            DecisionKind::VerifyRepair => Some(Self::VerifyRepair),
            DecisionKind::NotificationLevel => Some(Self::Notification),
            _ => None,
        }
    }

    /// The fork's fixed action id: Tamma's own name, never a path or a word of the work.
    pub const fn action_id(self) -> &'static str {
        match self {
            Self::TriageSize => "workflow.fork.triage_size",
            Self::FailureRecovery => "workflow.fork.failure_recovery",
            Self::ReviewResult => "workflow.fork.review_result",
            Self::VerifyRepair => "workflow.fork.verify_repair",
            Self::Notification => "workflow.fork.notification",
        }
    }

    /// Plain label for the Activity view.
    pub const fn label(self) -> &'static str {
        match self {
            Self::TriageSize => "Size the triaged issue",
            Self::FailureRecovery => "Recover from a failed step",
            Self::ReviewResult => "Act on a review",
            Self::VerifyRepair => "Repair the failing checks once more",
            Self::Notification => "Notify about a run event",
        }
    }

    /// Every step this fork knows, in the fixed order it is offered.
    pub const fn choices(self) -> &'static [&'static str] {
        match self {
            Self::TriageSize => &[CHOICE_SMALL, CHOICE_MEDIUM, CHOICE_LARGE, CHOICE_SPLIT],
            Self::FailureRecovery => &[
                CHOICE_RETRY,
                CHOICE_REPAIR,
                CHOICE_REPLAN,
                CHOICE_ASK_PERSON,
            ],
            Self::ReviewResult => &[CHOICE_FIX, CHOICE_ANSWER, CHOICE_DECLINE, CHOICE_ASK_PERSON],
            Self::VerifyRepair => &[CHOICE_ONCE_MORE, CHOICE_STOP_AND_ASK],
            Self::Notification => &[CHOICE_QUIET, CHOICE_NORMAL, CHOICE_URGENT],
        }
    }

    /// The full [`ChoiceSet`] of this fork (before any hard cap removes a step).
    pub fn choice_set(self) -> ChoiceSet {
        ChoiceSet {
            kind: self.kind(),
            options: self.choices().iter().map(|id| fork_option(id)).collect(),
        }
    }
}

/// Whether a fork step hands the decision to a person.
pub fn asks_person(id: &str) -> bool {
    matches!(id, CHOICE_ASK_PERSON | CHOICE_STOP_AND_ASK)
}

/// A fork step as a choice option. Every automated step has the same rank, so Jev may pick
/// any allowed one; a step that asks a person ranks above them all, so a rule that asks a
/// person is never loosened.
fn fork_option(id: &str) -> ChoiceOption {
    ChoiceOption::new(
        ChoiceId::new(id),
        fork_choice_label(id),
        u8::from(asks_person(id)),
    )
}

/// Plain label of a fork step.
pub fn fork_choice_label(id: &str) -> &'static str {
    match id {
        CHOICE_SMALL => "Small",
        CHOICE_MEDIUM => "Medium",
        CHOICE_LARGE => "Large",
        CHOICE_SPLIT => "Split into sub-issues",
        CHOICE_RETRY => "Retry",
        CHOICE_REPAIR => "Repair",
        CHOICE_REPLAN => "Plan again",
        CHOICE_ASK_PERSON => "Ask a person",
        CHOICE_FIX => "Fix",
        CHOICE_ANSWER => "Answer",
        CHOICE_DECLINE => "Decline",
        CHOICE_ONCE_MORE => "Once more",
        CHOICE_STOP_AND_ASK => "Stop and ask",
        CHOICE_QUIET => "Quiet",
        CHOICE_NORMAL => "Notify",
        CHOICE_URGENT => "Notify urgently",
        _ => "Option",
    }
}

/// What Jev reads about a fork step: when the step is right, in abstract terms.
pub(crate) fn fork_choice_description(id: &str) -> Option<&'static str> {
    Some(match id {
        CHOICE_SMALL => "Small: one focused change with few parts",
        CHOICE_MEDIUM => "Medium: a change across a few parts that one run can still finish",
        CHOICE_LARGE => "Large: a broad change that one run can finish only with care",
        CHOICE_SPLIT => "Split: too broad for one run, so it becomes several smaller issues",
        CHOICE_REPAIR => {
            "Repair: let the normal recovery repair the step, since the failure is not temporary"
        }
        CHOICE_REPLAN => "Plan again: the plan itself is wrong, so the work restarts from planning",
        CHOICE_ASK_PERSON => "Ask a person: only a person can resolve this, or the risk is high",
        CHOICE_FIX => "Fix: the review found real problems, so run another fix round",
        CHOICE_ANSWER => "Answer: the review asks a question that a reply settles, with no change",
        CHOICE_DECLINE => {
            "Decline: the remaining review notes are optional, so go on without another round"
        }
        CHOICE_ONCE_MORE => {
            "Once more: the failing checks are getting closer to passing, so repair again"
        }
        CHOICE_STOP_AND_ASK => {
            "Stop and ask: the repairs are not converging, so a person decides how to go on"
        }
        CHOICE_QUIET => "Quiet: routine news the person does not need to see now",
        CHOICE_NORMAL => "Notify: news the person should see when they next look",
        CHOICE_URGENT => "Notify urgently: the run is blocked until the person acts",
        _ => return None,
    })
}

/// Closed, text-free facts about the run at a fork. Only enums, counts and flags: no path,
/// name, branch, issue text or error message can be put here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkFacts {
    pub fork: WorkflowFork,
    /// Attempts or rounds already used at this fork.
    #[serde(default)]
    pub used: u16,
    /// The hard cap on them (`0` when the fork has none).
    #[serde(default)]
    pub cap: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<FailureClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_verdict: Option<ReviewVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_class: Option<NotificationClass>,
    /// Triage: the draft proposed a split.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_proposed: Option<bool>,
    /// Triage: the draft says the work needs a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_person: Option<bool>,
    /// Triage: the issue read as ambiguous.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ambiguous: Option<bool>,
}

impl ForkFacts {
    pub fn new(fork: WorkflowFork) -> Self {
        Self {
            fork,
            used: 0,
            cap: 0,
            failure_class: None,
            retryable: None,
            review_verdict: None,
            notification_class: None,
            split_proposed: None,
            needs_person: None,
            ambiguous: None,
        }
    }
}

/// One fork, as its caller lists it: the allowed steps after the hard caps, the rule's step,
/// and the abstract facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkAsk {
    pub fork: WorkflowFork,
    /// Allowed steps, a subset of [`WorkflowFork::choices`]; the caller's hard caps have
    /// already removed every step they do not allow.
    pub allowed: Vec<&'static str>,
    /// The step the normal rule takes. Always one of `allowed`.
    pub rule: &'static str,
    pub facts: ForkFacts,
    pub stage: Option<StageKind>,
    pub counts: DecisionCounts,
}

impl ForkAsk {
    /// A fork whose allowed steps are `allowed` (unknown ids are dropped, duplicates kept once,
    /// in the fork's fixed order) and whose rule takes `rule`. `None` when `rule` is not
    /// itself allowed: the caller's caps and its rule disagree, so nothing is asked.
    pub fn new(fork: WorkflowFork, allowed: &[&str], rule: &str) -> Option<Self> {
        let allowed: Vec<&'static str> = fork
            .choices()
            .iter()
            .copied()
            .filter(|c| allowed.contains(c))
            .collect();
        let rule = allowed.iter().copied().find(|c| *c == rule)?;
        Some(Self {
            fork,
            allowed,
            rule,
            facts: ForkFacts::new(fork),
            stage: None,
            counts: DecisionCounts::default(),
        })
    }

    pub fn with_facts(mut self, facts: ForkFacts) -> Self {
        self.facts = ForkFacts {
            fork: self.fork,
            ..facts
        };
        self
    }

    pub fn with_stage(mut self, stage: Option<StageKind>) -> Self {
        self.stage = stage;
        self
    }

    pub fn with_counts(mut self, counts: DecisionCounts) -> Self {
        self.counts = counts;
        self
    }

    /// The allowed steps as a [`ChoiceSet`].
    pub fn choice_set(&self) -> ChoiceSet {
        ChoiceSet {
            kind: self.fork.kind(),
            options: self.allowed.iter().map(|id| fork_option(id)).collect(),
        }
    }

    /// The governed request: ids and closed codes only. The rule's step is the local baseline.
    pub fn request(&self, project_id: &str, run_id: &str) -> DecisionRequest {
        let kind = self.fork.kind();
        let action_id = self.fork.action_id();
        // The fork itself is routing between allowed steps, not an act on the world: the acts
        // a step leads to are governed by their own checks. Level 0 keeps the dial from
        // turning a fork into a question for a person on its own.
        let mut abstract_view =
            AbstractContext::new(action_id, ActionCategory::PlatformAutomation, DIAL_MIN);
        abstract_view.traits.insert(ActionTrait::WorktreeScoped);
        abstract_view.counts = DecisionCounts {
            actions: 1,
            ..self.counts.clone()
        };
        abstract_view.stage = self.stage;
        abstract_view.fork = Some(self.facts.clone());
        DecisionRequest {
            project_id: project_id.to_owned(),
            run_id: run_id.to_owned(),
            kind,
            action: ActionRef::single(action_id, self.fork.label(), DIAL_MIN),
            concrete: LocalContext {
                baseline_choice: Some(ChoiceId::new(self.rule)),
                baseline_reason: Some(DecisionReason::new(super::ReasonCode::ForkRule)),
                ..Default::default()
            },
            abstract_view,
            choices: self.choice_set(),
        }
    }
}

/// How a fork was settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkSource {
    /// The normal rule (Jev off, unavailable, uncertain, out of set, or one allowed step).
    Rule,
    /// Jev chose an allowed step.
    Jev,
    /// Jev said none of the steps fits: a person is asked.
    JevAskedPerson,
    /// Jev said none of the steps fits, and no allowed step asks a person: the rule's step
    /// stands, and no older path asks again.
    JevKeptRule,
}

impl ForkSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Jev => "jev",
            Self::JevAskedPerson => "jev_asked_person",
            Self::JevKeptRule => "jev_kept_rule",
        }
    }
}

/// A settled fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkOutcome {
    pub fork: WorkflowFork,
    /// The step taken: always one of the allowed steps.
    pub choice: &'static str,
    /// The rule's step.
    pub rule: &'static str,
    pub source: ForkSource,
    pub decision: Decision,
    pub audit: AuditEvent,
}

impl ForkOutcome {
    /// True when the step differs from the one the rule takes.
    pub fn changed(&self) -> bool {
        self.choice != self.rule
    }

    /// The fork's record for the run's receipts: ids and closed codes only.
    pub fn receipt(&self) -> serde_json::Value {
        serde_json::json!({
            "fork": self.fork,
            "choice": self.choice,
            "rule": self.rule,
            "source": self.source.as_str(),
            "decider": self.decision.decider,
            "reasonCode": self.decision.reason.code(),
            "auditId": self.audit.audit_id,
        })
    }
}

/// Settles `ask` through the [`DecisionModule`] with `decider` (Jev in production) and returns
/// the step taken together with the module's abstract audit event.
pub fn decide_fork(
    ask: &ForkAsk,
    project_id: &str,
    run_id: &str,
    dial: u8,
    decider: Arc<dyn Decider>,
) -> ForkOutcome {
    let req = ask.request(project_id, run_id);
    // One allowed step leaves nothing to choose: the rule's step, without calling Jev.
    let decider: Arc<dyn Decider> = if ask.allowed.len() < 2 {
        Arc::new(RulesDecider)
    } else {
        decider
    };
    let (mut decision, mut audit) =
        DecisionModule::new(dial, decider, Arc::new(NoopAuditSink)).decide_with_audit(&req);
    let allowed = |id: &str| ask.allowed.iter().copied().find(|c| *c == id);
    // Jev settled the fork whenever the fast-decisions decider produced the outcome, even
    // when its step is the rule's own: the caller must then not ask again on an older path.
    let (choice, source) = match (&decision.outcome, &decision.choice, decision.decider) {
        (DecisionOutcome::Proceed, Some(choice), DeciderKind::FastDecisions) => {
            match allowed(choice.as_str()) {
                Some(c) => (c, ForkSource::Jev),
                None => (ask.rule, ForkSource::Rule),
            }
        }
        (DecisionOutcome::Escalate, _, DeciderKind::FastDecisions) => {
            match ask.allowed.iter().copied().find(|c| asks_person(c)) {
                Some(c) => (c, ForkSource::JevAskedPerson),
                // None of the steps fits and none asks a person: the rule's step stands.
                None => (ask.rule, ForkSource::JevKeptRule),
            }
        }
        _ => (ask.rule, ForkSource::Rule),
    };
    // The decision and its audit say the step the fork took, so they never contradict the
    // receipt: asking a person escalates; every other step proceeds.
    let outcome = if asks_person(choice) {
        DecisionOutcome::Escalate
    } else {
        DecisionOutcome::Proceed
    };
    let choice_id = ChoiceId::new(choice);
    decision.outcome = outcome;
    decision.escalate = outcome == DecisionOutcome::Escalate;
    decision.choice = Some(choice_id.clone());
    audit.outcome = outcome;
    audit.escalate = decision.escalate;
    audit.choice = Some(choice_id);
    ForkOutcome {
        fork: ask.fork,
        choice,
        rule: ask.rule,
        source,
        decision,
        audit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_fork_offers_its_documented_steps() {
        for fork in WorkflowFork::ALL {
            let set = fork.choice_set();
            assert_eq!(set.kind, fork.kind());
            assert_eq!(WorkflowFork::from_kind(fork.kind()), Some(fork));
            let ids: Vec<_> = set.options.iter().map(|o| o.id.as_str()).collect();
            let expected: &[&str] = match fork {
                WorkflowFork::TriageSize => &["small", "medium", "large", "split"],
                WorkflowFork::FailureRecovery => &["retry", "repair", "replan", "ask_person"],
                WorkflowFork::ReviewResult => &["fix", "answer", "decline", "ask_person"],
                WorkflowFork::VerifyRepair => &["once_more", "stop_and_ask"],
                WorkflowFork::Notification => &["quiet", "normal", "urgent"],
            };
            assert_eq!(ids, expected);
            for id in ids {
                assert!(fork_choice_description(id).is_some() || id == CHOICE_RETRY);
            }
        }
    }

    #[test]
    fn a_rule_outside_the_allowed_steps_asks_nothing() {
        assert!(ForkAsk::new(WorkflowFork::FailureRecovery, &["repair"], "retry").is_none());
        let ask = ForkAsk::new(
            WorkflowFork::FailureRecovery,
            &["ask_person", "bogus", "repair", "repair"],
            "repair",
        )
        .unwrap();
        assert_eq!(ask.allowed, ["repair", "ask_person"]);
    }

    #[test]
    fn automated_steps_rank_alike_and_asking_a_person_ranks_highest() {
        let set = WorkflowFork::FailureRecovery.choice_set();
        let id = ChoiceId::new;
        assert!(set.is_at_least_as_restrictive(&id("retry"), &id("repair")));
        assert!(set.is_at_least_as_restrictive(&id("repair"), &id("retry")));
        assert!(set.is_at_least_as_restrictive(&id("ask_person"), &id("retry")));
        assert!(!set.is_at_least_as_restrictive(&id("retry"), &id("ask_person")));
    }
}
