use super::{
    ChoiceId, Decider, DeciderKind, DeciderOutcome, DecisionKind, DecisionReason, DecisionRequest,
    ReasonCode,
};

/// Default decider reproducing today's deterministic rules for every [`DecisionKind`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RulesDecider;

impl Decider for RulesDecider {
    fn kind(&self) -> DeciderKind {
        DeciderKind::Rules
    }

    fn choose(&self, req: &DecisionRequest, dial: u8, _baseline: &ChoiceId) -> DeciderOutcome {
        if let Some(hint) = &req.concrete.baseline_choice {
            if req.choices.contains(hint) {
                let reason = req
                    .concrete
                    .baseline_reason
                    .clone()
                    .unwrap_or_else(|| DecisionReason::within_dial(dial));
                return DeciderOutcome::Choose {
                    choice: hint.clone(),
                    reason,
                };
            }
        }

        let (choice, reason) = match req.kind {
            DecisionKind::ToolApproval => {
                (ChoiceId::allow_once(), DecisionReason::within_dial(dial))
            }
            DecisionKind::PlanAcceptance => (ChoiceId::accept(), DecisionReason::within_dial(dial)),
            DecisionKind::ReviewAcceptance => {
                (ChoiceId::accept(), DecisionReason::within_dial(dial))
            }
            DecisionKind::Failure => (
                ChoiceId::stop_escalate(),
                DecisionReason::new(ReasonCode::FailureRequiresReview),
            ),
            DecisionKind::HelpRequest => {
                // Default rules do not guess a user help option automatically.
                return DeciderOutcome::Escalate {
                    reason: DecisionReason::new(ReasonCode::HelpRequiresHuman),
                };
            }
            DecisionKind::Completion => (
                ChoiceId::not_finished(),
                DecisionReason::new(ReasonCode::CompletionNeedsVerification),
            ),
            DecisionKind::PeerRequest => (ChoiceId::accept(), DecisionReason::within_dial(dial)),
            // A workflow fork always names its rule's step as the baseline hint; without one
            // there is no step to take automatically.
            DecisionKind::TriageSize
            | DecisionKind::FailureRecovery
            | DecisionKind::ReviewResult
            | DecisionKind::VerifyRepair
            | DecisionKind::NotificationLevel => {
                return DeciderOutcome::Escalate {
                    reason: DecisionReason::new(ReasonCode::NoLegalChoice),
                };
            }
        };

        if req.choices.contains(&choice) {
            DeciderOutcome::Choose { choice, reason }
        } else {
            DeciderOutcome::Escalate {
                reason: DecisionReason::new(ReasonCode::NoLegalChoice),
            }
        }
    }
}
