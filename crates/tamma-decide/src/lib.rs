//! Typed, batched orchestration decisions. Call synchronous engines on a blocking worker.
//! Governance and the interpretation of answers belong to the decision point's caller.
#![cfg_attr(test, allow(clippy::disallowed_types))]
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fmt::Debug, time::Duration};

pub const DECISION_EVALUATED: &str = "DECISION.EVALUATED";
/// Three-segment wire name required by the DCB envelope. The logical kind is DECISION_EVALUATED.
pub const DECISION_EVENT_TYPE: &str = "DECISION.EVALUATE.COMPLETED";
pub const DEFAULT_NOUL_CERTAINTY: f64 = 0.7;
pub const MAX_DEADLINE: Duration = Duration::from_millis(1500);
pub const MODEL: &str = "jev-1.14.0";
/// Name of the companion Noul the engine adds to every point that asks a Choice question:
/// "ask a person / none of these options fits". A confident yes makes the evaluation fall
/// back with [`NONE_FITS`], so the caller asks a person or keeps its normal rule.
pub const NONE_FITS_QUESTION: &str = "none_fits";
/// Fallback reason when the companion Noul says none of the options fits.
pub const NONE_FITS: &str = "none_fits";
/// Largest gap allowed between a Choice answer's `confidence` and the value the documented
/// formula gives for its chosen probability ([`choice_confidence`]). Jev sends two decimals:
/// rounding moves the reported confidence by up to 0.005 and the chosen probability by up to
/// 0.005, which the formula scales by `n / (n - 1)`, at most 2. So an honest answer is off by
/// at most 0.015; 0.02 leaves room for float error and nothing more.
pub const CONFIDENCE_TOLERANCE: f64 = 0.02;
/// Longest server-requested wait (`retry-after-ms` / `Retry-After`) honoured before one retry.
pub const RETRY_AFTER_CAP: Duration = Duration::from_secs(2);
/// Active TypeSafe Jev decision points.
pub const POINT_IDS: [&str; 7] = ["P1", "P2", "P3", "P4", "P5", "P6", "P7"];
/// Points that decide from real text alone: P1 (chat intent) and P2 (clarity check). They are
/// never sent without their real context, so in `abstract` mode they stay local.
pub const CONTEXT_POINTS: [&str; 2] = ["P1", "P2"];
/// Internal TypeSafe Jev point ID for the shared decision module (`JevDecider`).
pub const DECISION_MODULE_POINT_ID: &str = "decision_module";
/// Version of the Fast-decisions consent text. A consent given under an older text does not
/// count: nothing is sent until the person accepts the current text.
pub const CONSENT_VERSION: u32 = 2;

/// What Jev requests may carry. `full` (the default) sends each point's real context, with
/// known credential shapes redacted and nothing from secret files; `abstract` is an opt-in
/// privacy setting that sends only abstract wording.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ContextMode {
    #[default]
    Full,
    Abstract,
}
impl ContextMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Abstract => "abstract",
        }
    }
}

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
    /// The point's real context in `full` mode ([`point_context`]), sent only as untrusted
    /// data under [`point_context::UNTRUSTED_FIELD`] in the request state. Never serialized
    /// with the point, so it is not in the inputs hash, events or records.
    #[serde(skip)]
    pub context: Option<point_context::PointContext>,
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
            context: None,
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

mod state;
pub use state::{
    ApprovalState, ChatIntentState, ClarityState, DecisionState, DurationBucket, FailureClass,
    FailureTriageState, FileKind, IssueCategory, IssueSeverity, ModelSizeState,
    ModuleDecisionState, NotificationClass, NotificationState, PolicyDisposition, ReviewIssueTag,
    ReviewTriageState, ReviewVerdict, ReviewerKind, RoleKind, SizeBucket, StageKind, ToolKind,
    ToolOperation,
};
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
    /// Output tokens, when the service reported them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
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
    /// Jev said none of the offered options fits: ask a person where there is one,
    /// otherwise keep the normal rule (the evaluation already fell back).
    pub fn none_fits(&self) -> bool {
        self.fallback_reason.as_deref() == Some(NONE_FITS)
    }
}
/// Object-safe port shared by provider and workflow callers. Accessors read the same batch without additional I/O.
pub trait DecisionEngine: Debug + Send + Sync {
    /// Apply the effective catalog policy before building a batch or reserving its time budget.
    fn configure(&self, _point: &mut DecisionPoint) {}
    /// Returns `true` only when the user has consented, saved a TypeSafe key, AND turned on
    /// "Let fast decisions act (experimental)" (`decisions.act_enabled`). Defaults to `false`.
    fn decision_module_act_enabled(&self) -> bool {
        false
    }
    /// The user-selected small and large models for this role within the selected provider.
    fn role_model_pair(&self, _role: &str) -> Option<(String, String)> {
        None
    }
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation;
    /// [`DecisionEngine::evaluate`] for a call that belongs to a run (a workflow fork, #204):
    /// its usage is recorded under `usage`'s project and run ids. Engines that keep no usage
    /// answer as `evaluate`.
    fn evaluate_in(
        &self,
        point: &DecisionPoint,
        state: &DecisionState,
        _usage: &UsageScope,
    ) -> Evaluation {
        self.evaluate(point, state)
    }
    /// The context mode for Jev requests in `run_id` (a benchmark run's own, else the runtime
    /// setting).
    fn context_mode(&self, _run_id: Option<&str>) -> ContextMode {
        ContextMode::default()
    }
    /// Starts a benchmark run's Jev settings: every point acts with the run's thresholds.
    /// Only a benchmark (unattended) data folder accepts them.
    fn start_run(&self, _run_id: &str, _jev: &RunJev) -> Result<(), RunJevError> {
        Err(RunJevError::NotBenchmark)
    }
    /// An orchestrator chat for `run_id` started without Jev settings. The fixed points'
    /// calls belong to that run from now on: a benchmark run started earlier with that id
    /// keeps acting, and any other run (or none) ends the earlier benchmark run's act mode.
    fn enter_run(&self, _run_id: Option<&str>) {}
    /// The caller applied a Jev answer (the evaluation with this correlation id and
    /// `inputs_hash`) and it changed the outcome compared with the normal rule. Marks the call
    /// in the per-run Jev record.
    fn outcome_changed(&self, _correlation_id: uuid::Uuid, _inputs_hash: &str) {}
    /// Asks Jev an abstract reasoning question for the orchestrator (`jev.decide`) and records
    /// its usage as a `jev` row under `usage`. Engines without Jev answer `Unavailable`.
    fn reason(
        &self,
        _request: &ReasoningRequest,
        _usage: &UsageScope,
    ) -> Result<ReasoningAnswer, ReasoningError> {
        Err(ReasoningError::Unavailable("no_engine".into()))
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
            output_tokens: None,
            cost_usd: 0.0,
        }
    }
}

mod policy;
pub use policy::{DecisionSettings, PointPolicy, RoleModelPair, SETTINGS_KEYS};
mod jev;
pub use jev::{check_answers, choice_confidence, Candidate};
#[cfg(feature = "jev")]
pub use jev::{JevEngine, KeyCheckOutcome};
mod reasoning;
pub use reasoning::{
    check_abstract, ReasoningAnswer, ReasoningError, ReasoningRequest, ReasoningState, UsageScope,
    REASONING_POINT_ID,
};
mod run;
pub use run::{RunJev, RunJevError, BENCHMARK_POINTS, JEV_DECIDE_POINT};
pub mod approval_memory;
pub mod decision;
pub mod env_floor;
pub mod governance;
pub mod matrix;
pub mod netscan;
pub mod orchestrator;
pub mod point_context;
pub mod point_text;
pub mod review_triage;
pub mod signed_envelope;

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
        /// The real context each call carried, in call order.
        pub contexts: Mutex<Vec<Option<point_context::PointContext>>>,
        /// What [`DecisionEngine::context_mode`] answers.
        pub mode: ContextMode,
    }
    impl ScriptedEngine {
        pub fn new(expected: impl IntoIterator<Item = Evaluation>) -> Self {
            Self {
                expected: Mutex::new(expected.into_iter().collect()),
                captured: Mutex::default(),
                contexts: Mutex::default(),
                mode: ContextMode::Full,
            }
        }
        /// The same engine, answering `mode` for every run.
        pub fn with_mode(mut self, mode: ContextMode) -> Self {
            self.mode = mode;
            self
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
            self.contexts
                .lock()
                .expect("fixture lock")
                .push(point.context.clone());
            result
        }
        fn context_mode(&self, _run_id: Option<&str>) -> ContextMode {
            self.mode
        }
    }
}
