//! Typed, batched orchestration decisions. Call synchronous engines on a blocking worker.
//! Governance and the interpretation of answers belong to the decision point's caller.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fmt::Debug, time::Duration};

pub const DECISION_EVALUATED: &str = "DECISION.EVALUATED";
/// Three-segment wire name required by the DCB envelope. The logical kind is DECISION_EVALUATED.
pub const DECISION_EVENT_TYPE: &str = "DECISION.EVALUATE.COMPLETED";
pub const DEFAULT_NOUL_CERTAINTY: f64 = 0.7;
pub const MAX_DEADLINE: Duration = Duration::from_millis(1500);
pub const MODEL: &str = "jev-1.14.0";
pub const POINT_IDS: [&str; 7] = ["P1", "P2", "P3", "P4", "P5", "P6", "P7"];

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum DecisionMode {
    #[default]
    Off,
    Observe,
    Recommend,
    Act,
}

/// Choice criteria associate each option name with a description. Score levels are ordered from zero.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Question {
    Noul {
        instructions: String,
    },
    Choice {
        instructions: String,
        criteria: BTreeMap<String, String>,
    },
    Score {
        instructions: String,
        criteria: Vec<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Answer {
    Noul {
        noul: f64,
    },
    Choice {
        choice: String,
        confidence: f64,
        probabilities: BTreeMap<String, f64>,
    },
    Score {
        score: f64,
        confidence: f64,
        probabilities: BTreeMap<String, f64>,
    },
}

/// All named questions run together against one immutable redacted state.
#[derive(Clone, Debug, Serialize)]
pub struct DecisionPoint {
    pub id: String,
    pub questions: BTreeMap<String, Question>,
    pub thresholds: BTreeMap<String, f64>,
    pub mode: DecisionMode,
    #[serde(skip)]
    pub correlation_id: Option<uuid::Uuid>,
    #[serde(skip)]
    pub map_action: Option<ActionMapping>,
    pub deadline: Duration,
    pub retry_budget: u8,
}
impl DecisionPoint {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            questions: BTreeMap::new(),
            thresholds: BTreeMap::new(),
            mode: DecisionMode::Off,
            deadline: MAX_DEADLINE,
            correlation_id: None,
            map_action: None,
            retry_budget: 1,
        }
    }
    /// Both sides require the configured certainty. The middle band uses the baseline.
    pub fn noul_verdict(&self, probability: f64) -> Option<bool> {
        let certainty = self
            .thresholds
            .get("noul_certainty")
            .copied()
            .unwrap_or(DEFAULT_NOUL_CERTAINTY);
        if !(0.0..=1.0).contains(&probability) || !(0.5 < certainty && certainty <= 1.0) {
            return None;
        }
        if probability >= certainty {
            Some(true)
        } else if 1.0 - probability >= certainty {
            Some(false)
        } else {
            None
        }
    }

    pub fn registry() -> BTreeMap<String, Self> {
        POINT_IDS
            .into_iter()
            .map(|id| (id.into(), Self::new(id)))
            .collect()
    }
}

/// Only these summary fields can cross the network boundary.
#[derive(Default, Debug)]
pub struct StateBuilder {
    pub request: Option<String>,
    pub plan_summary: Option<String>,
    pub tool_name: Option<String>,
    pub tool_arguments: Option<String>,
    pub review_comment: Option<String>,
}
#[derive(Clone, Debug, Serialize)]
pub struct DecisionState(BTreeMap<&'static str, String>);
impl StateBuilder {
    pub fn build(self) -> Result<DecisionState, &'static str> {
        let mut fields = BTreeMap::new();
        for (name, value) in [
            ("request", self.request),
            ("plan_summary", self.plan_summary),
            ("tool_name", self.tool_name),
            ("tool_arguments", self.tool_arguments),
            ("review_comment", self.review_comment),
        ] {
            if let Some(value) = value {
                if value.len() > 16384 {
                    return Err("oversize_state");
                }
                fields.insert(name, tamma_core::redact::redact(&value));
            }
        }
        if serde_json::to_vec(&fields).expect("string map").len() > 16384 {
            return Err("oversize_state");
        }
        Ok(DecisionState(fields))
    }
}
/// Ledger-safe evaluation. The baseline action delegates to the existing deterministic or generative path.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Evaluation {
    pub point_id: String,
    pub inputs_hash: String,
    pub answers: BTreeMap<String, Answer>,
    pub option_order: BTreeMap<String, Vec<String>>,
    pub chosen_action: String,
    pub engine: String,
    pub fallback_reason: Option<String>,
    pub model: Option<String>,
    pub latency_ms: u64,
    pub input_tokens: u64,
    pub cost_usd: f64,
}
pub type Decision = Evaluation;
impl Evaluation {
    pub fn noul(&self, name: &str) -> Option<f64> {
        match self.answers.get(name)? {
            Answer::Noul { noul } => Some(*noul),
            _ => None,
        }
    }
    pub fn choice(&self, name: &str) -> Option<&str> {
        match self.answers.get(name)? {
            Answer::Choice { choice, .. } => Some(choice),
            _ => None,
        }
    }
    pub fn score(&self, name: &str) -> Option<f64> {
        match self.answers.get(name)? {
            Answer::Score { score, .. } => Some(*score),
            _ => None,
        }
    }
}
/// Object-safe port shared by provider and workflow callers. Accessors read the same batch without additional I/O.
pub trait DecisionEngine: Debug + Send + Sync {
    /// Apply the effective catalog policy before building a batch or reserving its time budget.
    fn configure(&self, _point: &mut DecisionPoint) {}
    /// The user-selected small and large models for this role within the selected provider.
    fn role_model_pair(&self, _role: &str) -> Option<(String, String)> {
        None
    }
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation;
    /// Includes builder rejection in the decision audit without retaining rejected bytes.
    fn evaluate_built(
        &self,
        point: &DecisionPoint,
        state: Result<DecisionState, &'static str>,
    ) -> Evaluation {
        match state {
            Ok(state) => self.evaluate(point, &state),
            Err(_) => RulesEngine::rejected_state(point),
        }
    }
    fn noul(&self, batch: &Evaluation, name: &str) -> Option<f64> {
        batch.noul(name)
    }
    fn choice<'a>(&self, batch: &'a Evaluation, name: &str) -> Option<&'a str> {
        batch.choice(name)
    }
    fn score(&self, batch: &Evaluation, name: &str) -> Option<f64> {
        batch.score(name)
    }
}
#[derive(Default, Debug)]
pub struct RulesEngine;
impl RulesEngine {
    pub fn rejected_state(point: &DecisionPoint) -> Evaluation {
        let mut evaluation = RulesEngine.evaluate(point, &DecisionState(BTreeMap::new()));
        evaluation.inputs_hash.clear();
        evaluation.fallback_reason = Some("oversize_state".into());
        evaluation
    }
}
impl DecisionEngine for RulesEngine {
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        let bytes = serde_json::to_vec(&(state, point)).expect("serializable decision input");
        Evaluation {
            point_id: point.id.clone(),
            inputs_hash: hex::encode(Sha256::digest(bytes)),
            answers: BTreeMap::new(),
            option_order: BTreeMap::new(),
            chosen_action: "baseline".into(),
            engine: "rules".into(),
            fallback_reason: Some("no_opinion".into()),
            model: None,
            latency_ms: 0,
            input_tokens: 0,
            cost_usd: 0.0,
        }
    }
}

mod policy;
pub use policy::{DecisionSettings, PointPolicy, RoleModelPair};
mod jev;
pub use jev::{Candidate, JevEngine};

/// Caller-defined mapping from a complete batch to a governed action and its weakest supporting evidence.
pub type ActionMapping = fn(&DecisionPoint, &BTreeMap<String, Answer>) -> Option<Candidate>;

#[cfg(feature = "test-fixtures")]
pub mod test_support {
    use super::*;
    use std::{collections::VecDeque, sync::Mutex};
    /// FIFO expectations for downstream point integrations. A missing or extra call fails the test.
    #[derive(Debug)]
    pub struct ScriptedEngine {
        expected: Mutex<VecDeque<Evaluation>>,
        pub captured: Mutex<Vec<(String, DecisionState)>>,
    }
    impl ScriptedEngine {
        pub fn new(expected: impl IntoIterator<Item = Evaluation>) -> Self {
            Self {
                expected: Mutex::new(expected.into_iter().collect()),
                captured: Mutex::default(),
            }
        }
        pub fn assert_exhausted(&self) {
            assert!(self.expected.lock().expect("fixture lock").is_empty());
        }
    }
    impl DecisionEngine for ScriptedEngine {
        fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
            let result = self
                .expected
                .lock()
                .expect("fixture lock")
                .pop_front()
                .expect("unexpected evaluation");
            assert_eq!(result.point_id, point.id);
            self.captured
                .lock()
                .expect("fixture lock")
                .push((point.id.clone(), state.clone()));
            result
        }
    }
}
