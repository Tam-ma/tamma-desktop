use std::fmt::Debug;
use std::sync::Arc;

use uuid::Uuid;

use super::{
    ActionEntry, ActionRef, ActionShape, AuditEvent, AuditSink, ChoiceId, DeciderKind, Decision,
    DecisionOutcome, DecisionReason, DecisionRequest, NoopAuditSink, PlanForecast, PlanVerdict,
    PlannedAction, PlannedPause, ReasonCode, RulesDecider, ALWAYS_HUMAN, DECISION_MADE_EVENT,
    DIAL_MAX,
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

    /// Evaluates `req` in dry-run preview mode using deterministic rules ONLY:
    /// - never acts or mutates state,
    /// - never emits an [`AuditEvent`] to the [`AuditSink`], and
    /// - never invokes remote or pluggable deciders (such as TypeSafe Jev).
    ///
    /// The returned [`Decision`] has an empty `audit_id` and `decider == DeciderKind::Rules`.
    pub fn preview(&self, req: &DecisionRequest) -> Decision {
        let dial = self.dial.min(DIAL_MAX);
        let eff = evaluate_actions(&req.action, dial);

        let (outcome, choice, reason) = if let Some((outcome, reason)) = eff.deterministic_outcome {
            let choice =
                if outcome == DecisionOutcome::Refuse && req.choices.contains(&ChoiceId::deny()) {
                    Some(ChoiceId::deny())
                } else {
                    None
                };
            (outcome, choice, reason)
        } else {
            Self::choose_rules_only(req, dial)
        };

        let escalate = outcome == DecisionOutcome::Escalate;
        let action_id = if eff.winning.action_id.trim().is_empty() {
            "unknown".to_owned()
        } else {
            eff.winning.action_id.clone()
        };

        Decision {
            outcome,
            escalate,
            choice,
            reason,
            decider: DeciderKind::Rules,
            action_id,
            level: eff.level,
            dial,
            audit_id: String::new(),
        }
    }

    /// Previews a planned sequence of actions using deterministic rules only (zero audit events,
    /// zero remote decider calls) and classifies whether the plan will run fully automatically,
    /// run automatically with later pauses, or require the user first.
    pub fn forecast_plan(&self, actions: &[PlannedAction]) -> PlanForecast {
        let dial = self.dial.min(DIAL_MAX);
        let mut decisions = Vec::with_capacity(actions.len());
        let mut pauses = Vec::new();

        for (index, planned) in actions.iter().enumerate() {
            let decision = self.preview(&planned.request);
            if !decision.is_proceed() {
                let step = if !planned.step.trim().is_empty() {
                    planned.step.clone()
                } else if !planned.request.action.primary.label.trim().is_empty() {
                    planned.request.action.primary.label.clone()
                } else {
                    decision.action_id.clone()
                };
                pauses.push(PlannedPause {
                    index,
                    step,
                    action_id: decision.action_id.clone(),
                    level: decision.level,
                    outcome: decision.outcome,
                    reason: decision.reason.clone(),
                });
            }
            decisions.push(decision);
        }

        let verdict = match pauses.first() {
            None => PlanVerdict::FullyAutomatic,
            Some(first) if first.index == 0 => PlanVerdict::NeedsYouFirst,
            Some(_) => PlanVerdict::AutomaticWithPauses,
        };

        PlanForecast {
            verdict,
            dial,
            pauses,
            decisions,
        }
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
            remembered: None,
            remembered_as: None,
            ask_reason: None,
            shape: ActionShape::for_action(&action_id, &req.action.parts),
            net_target: req.action.net_target.clone(),
            state_root_trigger: eff.winning.state_root_trigger.clone(),
            secret_token: req.action.secret_token.clone(),
            routing: None,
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

    fn choose_rules_only(
        req: &DecisionRequest,
        dial: u8,
    ) -> (DecisionOutcome, Option<ChoiceId>, DecisionReason) {
        let legal = req.choices.legal_for_dial(dial);
        if legal.is_empty() {
            return (
                DecisionOutcome::Escalate,
                None,
                DecisionReason::new(ReasonCode::NoLegalChoice),
            );
        }

        let fallback_seed = legal
            .iter()
            .max_by_key(|o| o.restrictiveness)
            .map(|o| o.id.clone())
            .expect("legal is non-empty");

        match RulesDecider.choose(req, dial, &fallback_seed) {
            DeciderOutcome::Escalate { reason } => (DecisionOutcome::Escalate, None, reason),
            DeciderOutcome::Refuse { reason } => {
                let deny = req.choices.contains(&ChoiceId::deny()).then(ChoiceId::deny);
                (DecisionOutcome::Refuse, deny, reason)
            }
            DeciderOutcome::Choose { choice, reason } if legal.iter().any(|o| o.id == choice) => {
                let outcome = if choice == ChoiceId::deny() {
                    DecisionOutcome::Refuse
                } else {
                    DecisionOutcome::Proceed
                };
                (outcome, Some(choice), reason)
            }
            DeciderOutcome::Defer { reason } => (DecisionOutcome::Escalate, None, reason),
            DeciderOutcome::Choose { .. } => (
                DecisionOutcome::Escalate,
                None,
                DecisionReason::new(ReasonCode::BaselineIllegal),
            ),
        }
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
            // A fast-decisions outcome may never loosen a deny baseline into an escalation.
            DeciderOutcome::Escalate { reason }
                if baseline_choice == ChoiceId::deny()
                    && self.decider.kind() == DeciderKind::FastDecisions =>
            {
                (
                    DecisionOutcome::Refuse,
                    Some(ChoiceId::deny()),
                    reason,
                    self.decider.kind(),
                )
            }
            DeciderOutcome::Escalate { reason } => {
                (DecisionOutcome::Escalate, None, reason, self.decider.kind())
            }
            DeciderOutcome::Refuse { reason } => {
                let deny = req.choices.contains(&ChoiceId::deny()).then(ChoiceId::deny);
                (DecisionOutcome::Refuse, deny, reason, self.decider.kind())
            }
            DeciderOutcome::Defer { reason } => {
                let outcome = if baseline_choice == ChoiceId::deny() {
                    DecisionOutcome::Refuse
                } else {
                    DecisionOutcome::Proceed
                };
                let final_reason = if reason.code() == ReasonCode::FastDecisionsFallback {
                    reason
                } else {
                    baseline_reason
                };
                (
                    outcome,
                    Some(baseline_choice),
                    final_reason,
                    DeciderKind::Rules,
                )
            }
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
                    let outcome = if baseline_choice == ChoiceId::deny() {
                        DecisionOutcome::Refuse
                    } else {
                        DecisionOutcome::Proceed
                    };
                    let reason = if req.choices.contains(&choice) {
                        DecisionReason::overrode_looser(&choice, &baseline_choice)
                    } else {
                        DecisionReason::overrode_invalid(&baseline_choice)
                    };
                    (outcome, Some(baseline_choice), reason, DeciderKind::Rules)
                }
            }
        }
    }
}

/// Convenience helper forecasting a planned sequence of actions at `dial` using rules-only
/// preview mode (zero audit events, zero remote decider calls).
pub fn forecast_planned_actions(dial: u8, actions: &[PlannedAction]) -> PlanForecast {
    DecisionModule::with_rules(dial).forecast_plan(actions)
}

#[cfg(test)]
mod precedence_tests {
    use super::*;

    const LEVELS: [Option<u8>; 8] = [
        None,
        Some(0),
        Some(1),
        Some(50),
        Some(99),
        Some(100),
        Some(101),
        Some(255),
    ];

    fn entry(level: Option<u8>, flags: u8) -> ActionEntry {
        let mut e = ActionEntry::unknown("a", "a");
        e.level = level;
        e.out_of_scope = flags & 1 != 0;
        e.force_human = flags & 2 != 0;
        e.refused = flags & 4 != 0;
        e.read_only_turn = flags & 8 != 0;
        e
    }

    /// Rule precedence across all 256 action levels and all 101 dial values.
    #[test]
    fn every_level_at_every_dial() {
        for dial in 0..=100u8 {
            for level in 0..=255u8 {
                let a = ActionRef::from_entry(entry(Some(level), 0));
                let out = evaluate_actions(&a, dial)
                    .deterministic_outcome
                    .map(|(o, _)| o);
                let want = (level > dial).then_some(DecisionOutcome::Escalate);
                assert_eq!(out, want, "level {level} dial {dial}");
            }
        }
    }

    /// Rule precedence across three combined actions over representative levels and all flag states.
    #[test]
    fn three_actions_on_a_grid() {
        let all: Vec<ActionEntry> = LEVELS
            .iter()
            .flat_map(|l| (0..16).map(|f| entry(*l, f)))
            .collect();
        for dial in [1u8, 50, 100] {
            for a in &all {
                for b in &all {
                    let mut r = ActionRef::from_entry(a.clone());
                    r.additional = vec![b.clone(), b.clone()];
                    for c in &all {
                        r.additional[1].level = c.level;
                        r.additional[1].out_of_scope = c.out_of_scope;
                        r.additional[1].force_human = c.force_human;
                        r.additional[1].refused = c.refused;
                        r.additional[1].read_only_turn = c.read_only_turn;
                        let e = [a, b, c];
                        let out = evaluate_actions(&r, dial).deterministic_outcome;
                        let kind = out.as_ref().map(|(o, _)| *o);
                        let max = e
                            .iter()
                            .map(|x| x.level.unwrap_or(101))
                            .max()
                            .unwrap_or(101);
                        if e.iter().any(|x| x.refused) {
                            assert_eq!(kind, Some(DecisionOutcome::Refuse));
                        } else if max >= 101 {
                            assert_eq!(kind, Some(DecisionOutcome::Escalate), "{e:?} at {dial}");
                            assert_ne!(out.map(|(_, r)| r.code()), Some(ReasonCode::ExceedsDial));
                        } else if e.iter().any(|x| x.out_of_scope || x.force_human) || max > dial {
                            assert_eq!(kind, Some(DecisionOutcome::Escalate));
                        } else {
                            assert_eq!(kind, None);
                        }
                    }
                }
            }
        }
    }
}
