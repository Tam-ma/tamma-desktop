//! The state each context mode sends: the seam where the daemon's real per-point builders plug in.
//!
//! `decisions.context_mode` (#206 / #212) is `full` (real context) or `abstract` (typed
//! categories only). The harness runs every case through one [`StateBuilder`] per mode. The
//! `full` builder sends P1 and P2 exactly as production does (their typed state and
//! [`PointContext`] through [`wire_state`]); for the other points it is still an interim one:
//! the typed state plus the case's redacted real context in an untrusted-data field. When more
//! production builders land, swap them in here without touching the runner, the metrics or the
//! cases.

use std::fmt::Debug;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use tamma_decide::{
    point_context::{wire_state, PointContext},
    ChatIntentState, ClarityState, ContextMode as Mode, DecisionState,
};

use crate::case::{redact, Case};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContextMode {
    Abstract,
    Full,
}

impl ContextMode {
    pub const ALL: [ContextMode; 2] = [ContextMode::Abstract, ContextMode::Full];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Abstract => "abstract",
            Self::Full => "full",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "abstract" => Some(Self::Abstract),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

/// Builds the state a case sends in one context mode. `None` skips the case in that mode.
pub trait StateBuilder: Debug + Send + Sync {
    fn build(&self, case: &Case) -> Option<Value>;
}

/// `abstract`: the case's typed state, nothing else.
#[derive(Debug, Default)]
pub struct AbstractState;

impl StateBuilder for AbstractState {
    fn build(&self, case: &Case) -> Option<Value> {
        if case.spec().full_only {
            return None;
        }
        case.state.clone()
    }
}

/// Interim `full`: the typed state (when there is one) plus the real context, redacted again on
/// the way out, under `untrusted`.
#[derive(Debug, Default)]
pub struct InterimFullState;

/// Field that carries outside text in `full` mode: the same field production uses
/// (`tamma_decide::point_context`).
pub use tamma_decide::point_context::UNTRUSTED_FIELD;

/// P1 and P2 as production builds them: `None` when the case isn't one of them, `Some(None)`
/// when production would have nothing to send (no text, or it names a secret file) and so
/// stays local.
fn production_full(case: &Case) -> Option<Option<Value>> {
    let text = |field: &str| case.context.get(field).and_then(Value::as_str);
    let (state, context) = match case.point.as_str() {
        "P1" => {
            let Some(message) = text("message") else {
                return Some(None);
            };
            (
                DecisionState::ChatIntent(ChatIntentState::of(message)),
                PointContext::p1(Mode::Full, message),
            )
        }
        "P2" => {
            let Some(issue) = text("issue") else {
                return Some(None);
            };
            (
                DecisionState::Clarity(ClarityState::of(issue, false)),
                PointContext::p2(Mode::Full, issue),
            )
        }
        _ => return None,
    };
    Some(context.map(|context| wire_state(&state, Some(&context))))
}

impl StateBuilder for InterimFullState {
    fn build(&self, case: &Case) -> Option<Value> {
        if let Some(state) = production_full(case) {
            return state;
        }
        let mut state = match &case.state {
            Some(Value::Object(map)) => map.clone(),
            _ => serde_json::Map::from_iter([("kind".to_owned(), json!(case.point))]),
        };
        if !case.context.is_empty() {
            state.insert(
                UNTRUSTED_FIELD.into(),
                redact(&Value::Object(case.context.clone())),
            );
        }
        Some(Value::Object(state))
    }
}

/// One builder per mode.
#[derive(Debug)]
pub struct Builders {
    pub abstract_mode: Box<dyn StateBuilder>,
    pub full: Box<dyn StateBuilder>,
}

impl Default for Builders {
    fn default() -> Self {
        Self {
            abstract_mode: Box::new(AbstractState),
            full: Box::new(InterimFullState),
        }
    }
}

impl Builders {
    pub fn get(&self, mode: ContextMode) -> &dyn StateBuilder {
        match mode {
            ContextMode::Abstract => self.abstract_mode.as_ref(),
            ContextMode::Full => self.full.as_ref(),
        }
    }
}
