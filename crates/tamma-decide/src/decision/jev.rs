use std::sync::Arc;

use crate::DecisionEngine;

use super::{
    AbstractContext, ChoiceId, Decider, DeciderKind, DeciderOutcome, DecisionReason,
    DecisionRequest, ReasonCode,
};

/// Pluggable TypeSafe Jev ("fast decisions") [`Decider`].
///
/// In this PR, acting is intentionally disabled (`act_enabled == false`) so Jev never
/// overrides or acts on decisions yet; the next PR adds the experimental opt-in to act.
///
/// By construction, this decider only ever inspects [`DecisionRequest::abstract_view`] and
/// [`DecisionRequest::choices`] — never [`DecisionRequest::concrete`].
#[derive(Debug, Clone)]
pub struct JevDecider {
    engine: Arc<dyn DecisionEngine>,
    act_enabled: bool,
}

impl JevDecider {
    /// Creates a pluggable Jev decider with acting disabled (observe/defer only).
    pub fn observe_only(engine: Arc<dyn DecisionEngine>) -> Self {
        Self {
            engine,
            act_enabled: false,
        }
    }

    /// Returns the underlying [`DecisionEngine`] port.
    pub fn engine(&self) -> &Arc<dyn DecisionEngine> {
        &self.engine
    }

    /// Always `false` in this PR; acting is enabled in a follow-up PR behind an opt-in flag.
    pub fn is_acting_enabled(&self) -> bool {
        self.act_enabled
    }

    /// Extracts the strictly abstract projection that Jev is permitted to see.
    pub fn abstract_input(req: &DecisionRequest) -> &AbstractContext {
        &req.abstract_view
    }
}

impl Decider for JevDecider {
    fn kind(&self) -> DeciderKind {
        DeciderKind::FastDecisions
    }

    fn choose(&self, req: &DecisionRequest, _dial: u8, _baseline: &ChoiceId) -> DeciderOutcome {
        let _abstract = Self::abstract_input(req);
        if !self.act_enabled {
            return DeciderOutcome::Defer {
                reason: DecisionReason::new(ReasonCode::FastDecisionsDisabled),
            };
        }
        // Unreachable in this PR (`act_enabled` is always false); defer safely.
        DeciderOutcome::Defer {
            reason: DecisionReason::new(ReasonCode::DeciderDeferred),
        }
    }
}
