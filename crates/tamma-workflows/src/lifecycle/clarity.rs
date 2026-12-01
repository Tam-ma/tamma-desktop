//! Clarity assessment stays permanently local on the user's own coding tool (P2 is disabled
//! for TypeSafe Jev so issue briefs and findings never leave the device).
use super::{AgentOutput, StageCtx};
use tamma_decide::DecisionEngine;

pub(super) fn assess(_engine: &dyn DecisionEngine, _ctx: &StageCtx) -> Option<AgentOutput> {
    None
}
