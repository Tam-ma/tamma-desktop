use std::fmt::Debug;
use std::sync::Arc;

use uuid::Uuid;

use super::{
    ActionEntry, ActionRef, AuditEvent, AuditSink, ChoiceId, DeciderKind, Decision,
    DecisionOutcome, DecisionReason, DecisionRequest, NoopAuditSink, ReasonCode, RulesDecider,
    ALWAYS_HUMAN, DECISION_MADE_EVENT, DIAL_MAX,
};

/// Result returned by a [`Decider`] when asked to choose for a non-escalating request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeciderOutcome {
    /// Choose one of the fixed choices from `req.choices`.
    Choose {
        choice: ChoiceId,
        reason: DecisionReason,
    },
    /// Tighten by escalating to a human ("Needs you").
    Escalate { reason: DecisionReason },
    /// Tighten by refusing outright without asking a human.
    Refuse { reason: DecisionReason },
    /// Decline to override the deterministic baseline (e.g. disabled, observe-only, or offline).
    Defer { reason: DecisionReason },
}

/// Pluggable decision-maker invoked by [`DecisionModule`] only after deterministic
/// escalation/refusal rules permit automation.
pub trait Decider: Debug + Send + Sync {
    /// Identifies this decider in [`Decision`] and [`AuditEvent`].
    fn kind(&self) -> DeciderKind;

    /// Chooses one option from `req.choices`, escalates, refuses, or defers to `baseline`.
    ///
    /// Implementations may only tighten relative to `baseline`; [`DecisionModule`]
    /// enforces this invariant and overrides any looser or illegal choice.
    fn choose(&self, req: &DecisionRequest, dial: u8, baseline: &ChoiceId) -> DeciderOutcome;
}

/// Evaluated summary of an [`ActionRef`] across one or more action entries.
struct EffectiveAction<'a> {
    winning: &'a ActionEntry,
    level: u8,
    deterministic_outcome: Option<(DecisionOutcome, DecisionReason)>,
}

fn evaluate_actions(action: &ActionRef, dial: u8) -> EffectiveAction<'_> {
    // 0. Hard refusal (e.g. non-interactive turn denying all tool requests) cannot proceed or
    // ask a human, while preserving the winning action's true level.
    if let Some(refused) = action.all_entries().find(|e| e.refused) {
        let lvl = action
            .all_entries()
            .map(|e| e.level.unwrap_or(ALWAYS_HUMAN))
            .max()
            .unwrap_or(ALWAYS_HUMAN);
        return EffectiveAction {
            winning: refused,
            level: lvl,
            deterministic_outcome: Some((
                DecisionOutcome::Refuse,
                refused
                    .force_reason
                    .clone()
                    .unwrap_or_else(|| DecisionReason::new(ReasonCode::NonInteractiveRefused)),
            )),
        };
    }

    // 1. Any unknown action escalates immediately.
    if let Some(unknown) = action.all_entries().find(|e| e.is_unknown()) {
        return EffectiveAction {
            winning: unknown,
            level: ALWAYS_HUMAN,
            deterministic_outcome: Some((
                DecisionOutcome::Escalate,
                DecisionReason::new(ReasonCode::UnknownAction),
            )),
        };
    }

    // 2. Any ALWAYS_HUMAN action escalates immediately.
    if let Some(always) = action.all_entries().find(|e| e.is_always_human()) {
        return EffectiveAction {
            winning: always,
            level: ALWAYS_HUMAN,
            deterministic_outcome: Some((
                DecisionOutcome::Escalate,
                DecisionReason::new(ReasonCode::AlwaysHuman),
            )),
        };
    }

    // 3. Multiple actions → highest level wins.
    let mut winning = &action.primary;
    let mut highest_level = winning.level.unwrap_or(ALWAYS_HUMAN);
    for entry in &action.additional {
        let lvl = entry.level.unwrap_or(ALWAYS_HUMAN);
        if lvl > highest_level {
            highest_level = lvl;
            winning = entry;
        }
    }

    // 4. Independent local scope failure (path / worktree / command / sandbox guard).
    if let Some(oos) = action.all_entries().find(|e| e.out_of_scope) {
        let lvl = highest_level.max(oos.level.unwrap_or(ALWAYS_HUMAN));
        return EffectiveAction {
            winning: if oos.level.unwrap_or(0) >= highest_level {
                oos
            } else {
                winning
            },
            level: lvl,
            deterministic_outcome: Some((
                DecisionOutcome::Escalate,
                oos.force_reason
                    .clone()
                    .unwrap_or_else(|| DecisionReason::new(ReasonCode::OutOfScope)),
            )),
        };
    }

    // 5. Explicit policy human-only override (e.g. Acceptor::Human or disabled action).
    if let Some(forced) = action.all_entries().find(|e| e.force_human) {
        return EffectiveAction {
            winning: if forced.level.unwrap_or(0) >= highest_level {
                forced
            } else {
                winning
            },
            level: highest_level,
            deterministic_outcome: Some((
                DecisionOutcome::Escalate,
                forced
                    .force_reason
                    .clone()
                    .unwrap_or_else(|| DecisionReason::new(ReasonCode::PolicyHumanRequired)),
            )),
        };
    }

    // 6. Deterministic threshold check: level <= dial proceeds; level > dial escalates.
    if highest_level > dial {
        return EffectiveAction {
            winning,
            level: highest_level,
            deterministic_outcome: Some((
                DecisionOutcome::Escalate,
                DecisionReason::exceeds_dial(highest_level, dial),
            )),
        };
    }

    EffectiveAction {
        winning,
        level: highest_level,
        deterministic_outcome: None,
    }
}

/// Shared decision module enforcing deterministic escalation/refusal, tighten-only choice
/// overrides, and abstract audit emission.
#[derive(Debug, Clone)]
pub struct DecisionModule {
    dial: u8,
    baseline: Arc<dyn Decider>,
    decider: Arc<dyn Decider>,
    audit_sink: Arc<dyn AuditSink>,
}

impl DecisionModule {
    /// Constructs a module with a configured [`Decider`] and [`AuditSink`].
    ///
    /// `dial` is clamped to `DIAL_MAX` (`100`) so it can never reach `ALWAYS_HUMAN` (`101`).
    pub fn new(dial: u8, decider: Arc<dyn Decider>, audit_sink: Arc<dyn AuditSink>) -> Self {
        Self {
            dial: dial.min(DIAL_MAX),
            baseline: Arc::new(RulesDecider),
            decider,
            audit_sink,
        }
    }

    /// Default module using today's deterministic [`RulesDecider`] and a no-op audit sink.
    pub fn with_rules(dial: u8) -> Self {
        Self::new(dial, Arc::new(RulesDecider), Arc::new(NoopAuditSink))
    }

    /// Replaces the baseline decider (defaults to [`RulesDecider`]).
    pub fn with_baseline(mut self, baseline: Arc<dyn Decider>) -> Self {
        self.baseline = baseline;
        self
    }

    /// Replaces the audit sink.
    pub fn with_audit_sink(mut self, audit_sink: Arc<dyn AuditSink>) -> Self {
        self.audit_sink = audit_sink;
        self
    }

    pub fn dial(&self) -> u8 {
        self.dial
    }

    /// Evaluates `req`, emits one [`AuditEvent`] to the configured [`AuditSink`], and returns
    /// the governed [`Decision`].
    pub fn decide(&self, req: &DecisionRequest) -> Decision {
        self.decide_with_audit(req).0
    }

    /// Evaluates `req`, emits one [`AuditEvent`] to the configured [`AuditSink`], and returns
    /// both the [`Decision`] and the emitted [`AuditEvent`] (useful for transactional outbox
    /// writes inside SQLite).
    pub fn decide_with_audit(&self, req: &DecisionRequest) -> (Decision, AuditEvent) {
        let dial = self.dial.min(DIAL_MAX);
        let eff = evaluate_actions(&req.action, dial);
        let audit_id = Uuid::now_v7().to_string();

        let (outcome, choice, reason, decider) = if let Some((outcome, reason)) =
            eff.deterministic_outcome
        {
            let choice =
                if outcome == DecisionOutcome::Refuse && req.choices.contains(&ChoiceId::deny()) {
                    Some(ChoiceId::deny())
                } else {
                    None
                };
            (outcome, choice, reason, DeciderKind::Rules)
        } else {
            self.choose_automated(req, dial)
        };

        let escalate = outcome == DecisionOutcome::Escalate;
        let action_id = if eff.winning.action_id.trim().is_empty() {
            "unknown".to_owned()
        } else {
            eff.winning.action_id.clone()
        };
        let action_label = if eff.winning.label.trim().is_empty() {
            "Unknown action".to_owned()
        } else {
            eff.winning.label.clone()
        };

        let audit = AuditEvent {
            audit_id: audit_id.clone(),
            event_type: DECISION_MADE_EVENT.to_owned(),
            project_id: req.project_id.clone(),
            run_id: req.run_id.clone(),
            kind: req.kind,
            action_id: action_id.clone(),
            action_label,
            level: eff.level,
            dial,
            outcome,
            escalate,
            choice: choice.clone(),
            reason: reason.clone(),
            decider,
            count: 1,
        };
        self.audit_sink.emit(&audit);

        let decision = Decision {
            outcome,
            escalate,
            choice,
            reason,
            decider,
            action_id,
            level: eff.level,
            dial,
            audit_id,
        };
        (decision, audit)
    }

    fn choose_automated(
        &self,
        req: &DecisionRequest,
        dial: u8,
    ) -> (
        DecisionOutcome,
        Option<ChoiceId>,
        DecisionReason,
        DeciderKind,
    ) {
        let legal = req.choices.legal_for_dial(dial);
        if legal.is_empty() {
            return (
                DecisionOutcome::Escalate,
                None,
                DecisionReason::new(ReasonCode::NoLegalChoice),
                DeciderKind::Rules,
            );
        }

        // Seed baseline lookup with the most restrictive legal option if no concrete hint exists.
        let fallback_seed = legal
            .iter()
            .max_by_key(|o| o.restrictiveness)
            .map(|o| o.id.clone())
            .expect("legal is non-empty");

        let (baseline_choice, baseline_reason) =
            match self.baseline.choose(req, dial, &fallback_seed) {
                DeciderOutcome::Escalate { reason } => {
                    return (DecisionOutcome::Escalate, None, reason, DeciderKind::Rules);
                }
                DeciderOutcome::Refuse { reason } => {
                    let deny = req.choices.contains(&ChoiceId::deny()).then(ChoiceId::deny);
                    return (DecisionOutcome::Refuse, deny, reason, DeciderKind::Rules);
                }
                DeciderOutcome::Choose { choice, reason }
                    if legal.iter().any(|o| o.id == choice) =>
                {
                    (choice, reason)
                }
                DeciderOutcome::Defer { reason } => {
                    return (DecisionOutcome::Escalate, None, reason, DeciderKind::Rules);
                }
                DeciderOutcome::Choose { .. } => {
                    return (
                        DecisionOutcome::Escalate,
                        None,
                        DecisionReason::new(ReasonCode::BaselineIllegal),
                        DeciderKind::Rules,
                    );
                }
            };

        // Ask the configured decider. Enforce tighten-only relative to `baseline_choice`.
        match self.decider.choose(req, dial, &baseline_choice) {
            DeciderOutcome::Escalate { reason } => {
                (DecisionOutcome::Escalate, None, reason, self.decider.kind())
            }
            DeciderOutcome::Refuse { reason } => {
                let deny = req.choices.contains(&ChoiceId::deny()).then(ChoiceId::deny);
                (DecisionOutcome::Refuse, deny, reason, self.decider.kind())
            }
            DeciderOutcome::Defer { .. } => (
                DecisionOutcome::Proceed,
                Some(baseline_choice),
                baseline_reason,
                DeciderKind::Rules,
            ),
            DeciderOutcome::Choose { choice, reason } => {
                let is_legal = legal.iter().any(|o| o.id == choice);
                let tightens_or_matches = req
                    .choices
                    .is_at_least_as_restrictive(&choice, &baseline_choice);

                if is_legal && tightens_or_matches {
                    let outcome = if choice == ChoiceId::deny() {
                        DecisionOutcome::Refuse
                    } else {
                        DecisionOutcome::Proceed
                    };
                    (outcome, Some(choice), reason, self.decider.kind())
                } else {
                    let reason = if req.choices.contains(&choice) {
                        DecisionReason::overrode_looser(&choice, &baseline_choice)
                    } else {
                        DecisionReason::overrode_invalid(&baseline_choice)
                    };
                    (
                        DecisionOutcome::Proceed,
                        Some(baseline_choice),
                        reason,
                        DeciderKind::Rules,
                    )
                }
            }
        }
    }
}
