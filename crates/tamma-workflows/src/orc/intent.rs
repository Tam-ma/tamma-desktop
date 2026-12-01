//! Chat intent and flow selection stay permanently local (P1 is disabled for TypeSafe Jev
//! so user messages never leave the device).
use tamma_decide::DecisionEngine;

const DEFAULT_INSTRUCTION: &str = "When asked to fix code, propose the change and call workflow.start with definition_id adl.issue-to-pr and the request in brief.";

pub(super) enum FlowHint {
    Baseline,
}

impl FlowHint {
    pub(super) fn instruction(&self) -> String {
        match self {
            Self::Baseline => DEFAULT_INSTRUCTION.into(),
        }
    }
}

pub(super) fn flow_hint(
    _engine: &dyn DecisionEngine,
    _text: &str,
    _message_id: &str,
) -> Option<FlowHint> {
    None
}
