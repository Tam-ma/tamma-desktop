use super::{ChoiceId, Decider, DeciderKind, DeciderOutcome, DecisionKind, DecisionRequest};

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
                    .unwrap_or_else(|| format!("automated by rules at dial {dial}"));
                return DeciderOutcome::Choose {
                    choice: hint.clone(),
                    reason,
                };
            }
        }

        let (choice, reason) = match req.kind {
            DecisionKind::ToolApproval => (
                ChoiceId::allow_once(),
                format!("tool within project scope at dial {dial}"),
            ),
            DecisionKind::PlanAcceptance => (
                ChoiceId::accept(),
                format!("plan acceptance automated at dial {dial}"),
            ),
            DecisionKind::ReviewAcceptance => (
                ChoiceId::accept(),
                format!("review acceptance automated at dial {dial}"),
            ),
            DecisionKind::Failure => (
                ChoiceId::stop_escalate(),
                "failure requires review by default rules".into(),
            ),
            DecisionKind::HelpRequest => {
                // Default rules do not guess a user help option automatically.
                return DeciderOutcome::Escalate {
                    reason: "help request requires human choice".into(),
                };
            }
            DecisionKind::Completion => (
                ChoiceId::not_finished(),
                "completion requires explicit verification".into(),
            ),
            DecisionKind::PeerRequest => (
                ChoiceId::accept(),
                format!("peer request automated at dial {dial}"),
            ),
        };

        if req.choices.contains(&choice) {
            DeciderOutcome::Choose { choice, reason }
        } else {
            DeciderOutcome::Escalate {
                reason: "no matching default rule choice".into(),
            }
        }
    }
}
