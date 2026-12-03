//! The state each context mode sends: the seam where the daemon's real per-point builders plug in.
//!
//! `decisions.context_mode` (#206 / #212) is `full` (real context) or `abstract` (typed
//! categories only). The harness runs every case through one [`StateBuilder`] per mode. For
//! the shipped points (P1–P7) and `jev.decide`, both builders send exactly what production
//! sends: the typed state and, in `full` mode, the point's [`PointContext`] through
//! [`wire_state`] (for `jev.decide`, what production's `ReasoningRequest` builds from the
//! tool's arguments). For the placeholder points (the #204 forks, the #205 borderline check)
//! the `full` builder is still an interim one: the state plus the case's redacted context in
//! the untrusted-data field. When their production builders land, swap them in here without
//! touching the runner, the metrics or the cases.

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

    /// The same mode as production names it.
    pub fn decide(self) -> Mode {
        match self {
            Self::Abstract => Mode::Abstract,
            Self::Full => Mode::Full,
        }
    }
}

/// Builds the state a case sends in one context mode. `None` skips the case in that mode.
pub trait StateBuilder: Debug + Send + Sync {
    fn build(&self, case: &Case) -> Option<Value>;
}

/// The case's typed state, when it parses as one of production's.
fn typed(case: &Case) -> Option<DecisionState> {
    serde_json::from_value(case.state.clone()?).ok()
}

/// `abstract`: the typed state, nothing else. For `jev.decide`, the state production builds
/// when it accepts the arguments as abstract (its context then goes with the question).
#[derive(Debug, Default)]
pub struct AbstractState;

impl StateBuilder for AbstractState {
    fn build(&self, case: &Case) -> Option<Value> {
        if case.spec().full_only {
            return None;
        }
        if case.spec().from_case {
            return Some(wire_state(
                &case.reasoning(ContextMode::Abstract)?.state(),
                None,
            ));
        }
        match typed(case) {
            Some(state) => Some(wire_state(&state, None)),
            None => case.state.clone(),
        }
    }
}

/// `full`: what production sends for the shipped points; for the placeholder points, the state
/// plus the real context, redacted again on the way out, under `untrusted`.
#[derive(Debug, Default)]
pub struct FullState;

/// Field that carries outside text in `full` mode: the same field production uses
/// (`tamma_decide::point_context`).
pub use tamma_decide::point_context::UNTRUSTED_FIELD;

/// A list field as production labels it: `(<prefix>_<index>, text)`.
fn labelled(case: &Case, field: &str, prefix: &str) -> Vec<(String, String)> {
    case.context
        .get(field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .enumerate()
        .map(|(index, text)| (format!("{prefix}_{index}"), text.to_owned()))
        .collect()
}

/// A shipped point as production builds it: `None` when the case is a placeholder point's,
/// `Some(None)` when production would send nothing and so stays local (P1/P2 without text or
/// whose text names a secret file, a P3–P7 case without a typed state, refused `jev.decide`
/// arguments).
fn production_full(case: &Case) -> Option<Option<Value>> {
    const FULL: Mode = Mode::Full;
    let text = |field: &str| case.context.get(field).and_then(Value::as_str);
    let or_empty = |field: &str| text(field).unwrap_or_default();
    if case.spec().from_case {
        return Some(
            case.reasoning(ContextMode::Full)
                .map(|request| wire_state(&request.state(), request.point().context.as_ref())),
        );
    }
    let context = match case.point.as_str() {
        // P1 and P2 decide from their text alone: without it production sends nothing.
        "P1" => {
            let Some(message) = text("message") else {
                return Some(None);
            };
            let state = DecisionState::ChatIntent(ChatIntentState::of(message));
            return Some(PointContext::p1(FULL, message).map(|c| wire_state(&state, Some(&c))));
        }
        "P2" => {
            let Some(issue) = text("issue") else {
                return Some(None);
            };
            // In the workflow catalog the clarity check (`ambiguity`) takes the research
            // stage's Findings as input, so production asks with `has_findings: true`.
            let state = DecisionState::Clarity(ClarityState::of(issue, true));
            return Some(PointContext::p2(FULL, issue).map(|c| wire_state(&state, Some(&c))));
        }
        "P3" => PointContext::p3(FULL, or_empty("task")),
        "P4" => PointContext::p4(
            FULL,
            or_empty("tool"),
            case.context.get("input").unwrap_or(&Value::Null),
        ),
        "P5" => PointContext::p5(
            FULL,
            or_empty("review_summary"),
            labelled(case, "review_issues", "severity"),
            labelled(case, "prior_blockers", "addresses_comment"),
        ),
        "P6" => PointContext::p6(FULL, or_empty("failure"), or_empty("log")),
        "P7" => PointContext::p7(FULL, or_empty("summary")),
        _ => return None,
    };
    // P3–P7 send their typed state with or without context.
    Some(typed(case).map(|state| wire_state(&state, context.as_ref())))
}

impl StateBuilder for FullState {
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
            full: Box::new(FullState),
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
