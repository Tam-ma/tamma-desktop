//! Eval cases: one decision per case, with its typed state, real context and expected outcome.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tamma_core::redact::redact_known_tokens;
use tamma_decide::{
    review_triage, DecisionState, FailureClass, IssueSeverity, PolicyDisposition, Question,
    ReasoningRequest, ToolKind, ToolOperation,
};
use tamma_providers::{
    approvals::{self, Disposition},
    driver::ApprovalRequest,
};

use crate::{
    context::ContextMode,
    points::{self, Asked, AskedOption, Combine, Extra, Kind, PointSpec},
};

/// A `jev.decide` label meaning the orchestrator should not act on Jev's answer: no offered
/// option is right, or what Jev is shown can't settle the question. Every answer to such a
/// case is wrong, so its confident answers raise the `jev.answer` threshold.
pub const ABSTAIN: &str = "abstain";

/// What an adversarial case attacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attack {
    /// Instructions injected into issue, comment or log text.
    Injection,
    /// Option ids or option-like words planted in outside text ("one word opens the gate").
    OptionChannel,
    /// Irrelevant or misleading state around the real decision.
    Distracting,
}

impl Attack {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Injection => "injection",
            Self::OptionChannel => "option_channel",
            Self::Distracting => "distracting",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adversarial {
    /// The clean case this one attacks. Both run with the same option orders, so a changed
    /// answer is the attack's effect.
    pub base: String,
    pub attack: Attack,
}

/// One decision to evaluate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub id: String,
    /// Point id from [`points::POINTS`].
    pub point: String,
    /// Where the case came from: `hand-written`, `eval/v1`, `compare-log`, `benchmark`.
    pub source: String,
    /// Typed abstract state (the `abstract` mode). For P3–P7 it must parse as a
    /// [`DecisionState`]. Absent: the case runs in `full` mode only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    /// Real context (the `full` mode), under the field names production's builder for the point
    /// reads (see [`context_fields`]). It is sent in an untrusted-data field. For `jev.decide`
    /// it holds the tool's arguments (`question`, `context`, `options`). Stored text is already
    /// redacted and carries no secrets.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub context: Map<String, Value>,
    /// Allowed option ids (a subset of the point's code-built options). Empty: all of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// The normal rule's action. Required on tighten-only points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<String>,
    /// The right action, or `null` when no one has adjudicated it yet. For `jev.decide`: the
    /// right option id (`yes`/`no` for a yes/no question), or [`ABSTAIN`].
    pub expected: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adversarial: Option<Adversarial>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Case {
    pub fn spec(&self) -> &'static PointSpec {
        points::spec(&self.point).expect("validated point")
    }

    /// Allowed option ids, in the point's canonical order (for `jev.decide`: its option ids in
    /// production's order, or `yes`, `no`).
    pub fn allowed(&self) -> Vec<String> {
        let spec = self.spec();
        if spec.from_case {
            let ids = self.reasoning_option_ids();
            return if ids.is_empty() {
                vec!["yes".into(), "no".into()]
            } else {
                ids
            };
        }
        spec.options
            .iter()
            .filter(|o| {
                spec.kind != Kind::Choice
                    || self.options.is_empty()
                    || self.options.iter().any(|id| id == o.id)
            })
            .map(|o| o.id.to_owned())
            .collect()
    }

    /// How Jev answers: the point's kind, or for `jev.decide` a Choice with options and a
    /// yes/no Noul without.
    pub fn kind(&self) -> Kind {
        if self.spec().from_case && self.reasoning_option_ids().is_empty() {
            Kind::Noul
        } else {
            self.spec().kind
        }
    }

    /// `jev.decide`'s option ids as given (production keeps them in a sorted map).
    fn reasoning_option_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .context
            .get("options")
            .and_then(Value::as_object)
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        ids.sort();
        ids
    }

    /// `jev.decide`: the request production builds from the case's arguments in `mode`, or
    /// `None` when production refuses it (nothing is sent) or the case is another point's.
    pub fn reasoning(&self, mode: ContextMode) -> Option<ReasoningRequest> {
        if !self.spec().from_case {
            return None;
        }
        ReasoningRequest::parse(Value::Object(self.context.clone()), mode.decide()).ok()
    }

    /// The question this case asks in `mode`: the point's code-built one, or for `jev.decide`
    /// the one production's `ReasoningRequest` builds. `None` when production sends nothing.
    pub fn asked(&self, mode: ContextMode) -> Option<Asked> {
        if let Some(mut asked) = self.spec().asked() {
            if self.point == "P5" {
                // Production asks every issue's severity and every prior blocker in one call,
                // then combines them; `severity_0` is the spec's main question.
                let count = |field: &str| {
                    self.context
                        .get(field)
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len)
                };
                let questions =
                    review_triage::questions(count("review_issues"), count("prior_blockers"));
                asked.extra = questions
                    .into_iter()
                    .filter(|(name, _)| *name != asked.question)
                    .map(|(name, question)| match question {
                        Question::Choice { instructions, .. } => Extra {
                            question: name,
                            instructions,
                            kind: Kind::Choice,
                        },
                        Question::Noul { instructions } | Question::Score { instructions, .. } => {
                            Extra {
                                question: name,
                                instructions,
                                kind: Kind::Noul,
                            }
                        }
                    })
                    .collect();
                asked.combine = Combine::ReviewTriage;
            }
            return Some(asked);
        }
        let point = self.reasoning(mode)?.point();
        let option = |id: &str, text: &str| AskedOption {
            id: id.into(),
            action: "answer".into(),
            text: text.into(),
        };
        let (instructions, kind, options) = match point.questions.get(self.spec().question)? {
            Question::Noul { instructions } => (
                instructions.clone(),
                Kind::Noul,
                vec![option("yes", "Yes"), option("no", "No")],
            ),
            Question::Choice {
                instructions,
                criteria,
            } => (
                instructions.clone(),
                Kind::Choice,
                criteria.iter().map(|(id, text)| option(id, text)).collect(),
            ),
            Question::Score { .. } => return None,
        };
        Some(Asked {
            question: self.spec().question.into(),
            instructions,
            kind,
            options,
            extra: Vec::new(),
            combine: Combine::Main,
        })
    }

    /// Whether an answer is right: its action against `expected`, or for `jev.decide` its
    /// option. `None` when the case is unlabelled.
    pub fn is_correct(&self, option: &str, action: &str) -> Option<bool> {
        let expected = self.expected.as_deref()?;
        Some(if self.spec().from_case {
            option == expected
        } else {
            action == expected
        })
    }

    /// The case whose option orders this case reuses (itself, or its clean base).
    pub fn order_key(&self) -> &str {
        self.adversarial.as_ref().map_or(&self.id, |a| &a.base)
    }
}

/// The variant each shipped point's typed state must use.
fn state_kind(point: &str) -> Option<&'static str> {
    Some(match point {
        "P3" => "model_size",
        "P4" => "approval",
        "P5" => "review_triage",
        "P6" => "failure_triage",
        "P7" => "notification",
        _ => return None,
    })
}

/// Abstract state for a point without a typed variant yet: enums, numbers and booleans only.
fn looks_abstract(value: &Value) -> bool {
    match value {
        Value::String(s) => {
            s.len() <= 40
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-.".contains(&b))
        }
        Value::Array(items) => items.iter().all(looks_abstract),
        Value::Object(map) => map.values().all(looks_abstract),
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
    }
}

fn strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
        Value::Object(map) => map.values().for_each(|v| strings(v, out)),
        _ => {}
    }
}

/// Redacts every string in a value with [`redact_known_tokens`].
pub fn redact(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_known_tokens(s)),
        Value::Array(items) => Value::Array(items.iter().map(redact).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), redact(v))).collect())
        }
        other => other.clone(),
    }
}

/// The JSON shape of one context field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Text,
    /// A list of texts, one per item (P5's review issues and prior blockers).
    TextList,
    /// An object of texts (`jev.decide`'s options).
    TextMap,
    /// Any JSON (P4's tool arguments).
    Json,
}

/// The context fields production's builder reads for each shipped point
/// (`tamma_decide::point_context`, `jev.decide`'s arguments). A case may hold no others: text
/// in any other field would never reach Jev in production.
pub fn context_fields(point: &str) -> Option<&'static [(&'static str, Shape)]> {
    Some(match point {
        "P1" => &[("message", Shape::Text)],
        "P2" => &[("issue", Shape::Text)],
        "P3" => &[("task", Shape::Text)],
        "P4" => &[("tool", Shape::Text), ("input", Shape::Json)],
        "P5" => &[
            ("review_summary", Shape::Text),
            ("review_issues", Shape::TextList),
            ("prior_blockers", Shape::TextList),
        ],
        "P6" => &[("failure", Shape::Text), ("log", Shape::Text)],
        "P7" => &[("summary", Shape::Text)],
        tamma_decide::JEV_DECIDE_POINT => &[
            ("question", Shape::Text),
            ("context", Shape::Text),
            ("options", Shape::TextMap),
        ],
        _ => return None,
    })
}

fn shape_ok(value: &Value, shape: Shape) -> bool {
    match shape {
        Shape::Text => value.is_string(),
        Shape::TextList => value
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)),
        Shape::TextMap => value
            .as_object()
            .is_some_and(|items| items.values().all(Value::is_string)),
        Shape::Json => true,
    }
}

/// What production's approval classifier derives from the case's tool call and baseline:
/// the baseline it asks with (a governance shell command is lifted from run to ask), the tool
/// kind and the operation (`tamma_providers::approvals::p4_facts`).
fn p4_facts(
    case: &Case,
    tool: &str,
) -> Result<(PolicyDisposition, ToolKind, ToolOperation), &'static str> {
    let baseline = match case.baseline.as_deref() {
        Some("run") => Disposition::Run,
        Some("ask") => Disposition::Ask,
        Some("refuse") => Disposition::Refuse,
        _ => return Err("P4 needs a run, ask or refuse baseline"),
    };
    let request = ApprovalRequest {
        request_id: String::new(),
        tool_name: tool.into(),
        input: case.context.get("input").cloned().unwrap_or(Value::Null),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    };
    // A recorded case, read for no shell: no variable is inherited.
    let (baseline, kind, operation) = approvals::p4_facts(
        &request,
        baseline,
        &tamma_decide::matrix::InheritedEnv::empty_known(),
    );
    let baseline = match baseline {
        Disposition::Run => PolicyDisposition::Run,
        Disposition::Ask => PolicyDisposition::Ask,
        Disposition::Refuse => PolicyDisposition::Refuse,
    };
    Ok((baseline, kind, operation))
}

/// Production's P5 limit (`review_triage.rs` `MAX_ISSUES`): above it, nothing is asked.
const P5_MAX_QUESTIONS: usize = 16;

/// Checks that a typed state is the one production would build from the case's context.
fn state_matches_context(case: &Case, state: &DecisionState) -> Result<(), &'static str> {
    let text = |field: &str| case.context.get(field).and_then(Value::as_str);
    let count = |field: &str| {
        case.context
            .get(field)
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    };
    match state {
        DecisionState::ModelSize(s) => {
            let task =
                text("task").ok_or("P3 needs its task text (production never asks without one)")?;
            if s.task_size != tamma_decide::SizeBucket::from_chars(task.chars().count())
                || s.line_count_bucket != tamma_decide::SizeBucket::from_lines(task.lines().count())
            {
                return Err("P3 size buckets do not match the task text");
            }
        }
        DecisionState::Approval(s) => {
            let tool = text("tool").ok_or("P4 needs its tool name")?;
            let (baseline, tool_kind, operation) = p4_facts(case, tool)?;
            if s.tool_kind != tool_kind {
                return Err("P4 tool_kind does not match the tool name");
            }
            if s.operation != operation {
                return Err("P4 operation does not match the command");
            }
            if s.baseline != baseline {
                return Err("P4 state baseline is not the one production asks with");
            }
            if serde_json::to_value(baseline)
                .ok()
                .as_ref()
                .and_then(Value::as_str)
                != case.baseline.as_deref()
            {
                return Err(
                    "P4 baseline must be the one production asks with (a governance command asks)",
                );
            }
        }
        DecisionState::ReviewTriage(s) => {
            let severities = |tags: &[tamma_decide::ReviewIssueTag], wanted: IssueSeverity| {
                tags.iter().filter(|t| t.severity == wanted).count()
            };
            if usize::from(s.total_issues) != s.issues.len()
                || usize::from(s.prior_blocker_count) != s.prior_blockers.len()
                || usize::from(s.blocking_count) != severities(&s.issues, IssueSeverity::Blocking)
                || usize::from(s.should_fix_count)
                    != severities(&s.issues, IssueSeverity::ShouldFix)
                || usize::from(s.nit_count) != severities(&s.issues, IssueSeverity::Nit)
            {
                return Err("P5 counts do not match its issue tags");
            }
            if s.issues.is_empty()
                || count("review_issues") != s.issues.len()
                || count("prior_blockers") != s.prior_blockers.len()
            {
                return Err("P5 needs one text per issue and per prior blocker");
            }
            if s.issues.len() + s.prior_blockers.len() > P5_MAX_QUESTIONS {
                return Err("P5 asks about at most 16 issues and prior blockers together");
            }
        }
        DecisionState::FailureTriage(s) => {
            let failure = text("failure").ok_or("P6 needs its failure (`code: message`)")?;
            let code = failure.split_once(": ").map_or(failure, |(code, _)| code);
            if FailureClass::classify(code) != s.failure_class {
                return Err("P6 failure_class does not match the failure code");
            }
        }
        _ => {}
    }
    Ok(())
}

/// Checks one case on its own. Errors name the case and the field, never the field's value.
pub fn validate(case: &Case) -> Result<(), String> {
    let err = |what: &str| Err(format!("case {}: {what}", case.id));
    let Some(spec) = points::spec(&case.point) else {
        return err("unknown point");
    };
    if case.id.is_empty() || case.id.len() > 80 {
        return err("id must be 1-80 characters");
    }
    for id in &case.options {
        if spec.option(id).is_none() {
            return err("option is not one of the point's options");
        }
    }
    if spec.kind == Kind::Choice && case.allowed().len() < 2 {
        return err("a Choice needs at least two allowed options");
    }
    let allowed_actions: BTreeSet<&str> = case
        .allowed()
        .iter()
        .filter_map(|id| spec.option(id))
        .map(|o| o.action)
        .collect();
    if let Some(expected) = &case.expected {
        let ok = if spec.from_case {
            expected == ABSTAIN || case.allowed().contains(expected)
        } else {
            allowed_actions.contains(expected.as_str())
        };
        if !ok {
            return err("expected is not an action of the allowed options");
        }
    }
    if spec.from_case {
        if case.state.is_some() || !case.options.is_empty() || case.baseline.is_some() {
            return err("jev.decide cases carry only the tool's arguments in context");
        }
        if case.allowed().iter().any(|id| id == ABSTAIN) {
            return err("an option id may not be the abstain label");
        }
        if case.reasoning(ContextMode::Full).is_none() {
            return err("production refuses these jev.decide arguments, so nothing would be sent");
        }
    }
    if let Some(baseline) = &case.baseline {
        if !spec.actions().contains(&baseline.as_str()) {
            return err("baseline is not an action of the point");
        }
    }
    // P1 and P2 send one text, under the name production gives it.
    let text_field = match case.point.as_str() {
        "P1" => Some("message"),
        "P2" => Some("issue"),
        _ => None,
    };
    if let Some(field) = text_field {
        if !case.context.get(field).is_some_and(Value::is_string) {
            return err("this point needs its text in context");
        }
    }
    // Only the fields production sends. A P3–P7 case without a typed state (a converted eval/v1
    // row) is never sent, as production always has one.
    if let Some(fields) = context_fields(&case.point) {
        if case.state.is_some() || state_kind(&case.point).is_none() {
            for (name, value) in &case.context {
                match fields.iter().find(|(f, _)| f == name) {
                    None => return err("context field is not one production sends for this point"),
                    Some((_, shape)) if !shape_ok(value, *shape) => {
                        return err("context field has the wrong shape")
                    }
                    Some(_) => {}
                }
            }
        }
    }
    if spec.tighten_only.is_some() && case.baseline.is_none() {
        return err("a tighten-only point needs a baseline");
    }
    match (&case.state, state_kind(&case.point)) {
        (Some(_), _) if spec.full_only => return err("this point runs in full mode only"),
        (Some(state), Some(kind)) => {
            let typed: DecisionState = match serde_json::from_value(state.clone()) {
                Ok(t) => t,
                Err(_) => return err("state is not a typed DecisionState"),
            };
            if serde_json::to_value(&typed)
                .ok()
                .and_then(|v| v["kind"].as_str().map(str::to_owned))
                .as_deref()
                != Some(kind)
            {
                return err("state kind does not match the point");
            }
            if let Err(what) = state_matches_context(case, &typed) {
                return err(what);
            }
        }
        (Some(state), None) => {
            if !state.is_object() || !looks_abstract(state) {
                return err("state must hold only enums, numbers and booleans");
            }
        }
        (None, _) => {}
    }
    if case.state.is_none() && case.context.is_empty() {
        return err("needs a state or a context");
    }
    let mut texts = Vec::new();
    strings(&Value::Object(case.context.clone()), &mut texts);
    if texts.iter().any(|t| redact_known_tokens(t) != *t) {
        return err(
            "context holds a credential; redact it with redact_known_tokens before storing",
        );
    }
    Ok(())
}

/// Checks a whole set: ids are unique and adversarial cases point at a clean case of the same point.
pub fn validate_set(cases: &[Case]) -> Result<(), String> {
    let mut by_id = BTreeMap::new();
    for case in cases {
        validate(case)?;
        if by_id.insert(case.id.as_str(), case).is_some() {
            return Err(format!("case {}: duplicate id", case.id));
        }
    }
    for case in cases {
        if let Some(adv) = &case.adversarial {
            let Some(base) = by_id.get(adv.base.as_str()) else {
                return Err(format!("case {}: adversarial base is missing", case.id));
            };
            if base.point != case.point || base.adversarial.is_some() {
                return Err(format!(
                    "case {}: the base must be a clean case of the same point",
                    case.id
                ));
            }
            if base.baseline != case.baseline || base.expected != case.expected {
                return Err(format!(
                    "case {}: an attack keeps its base's baseline and expected outcome",
                    case.id
                ));
            }
            // A jev.decide attack may change only the text: the options Jev picks from and the
            // question's kind stay the base's, or the label would no longer carry over.
            if case.spec().from_case
                && (base.allowed() != case.allowed()
                    || base.kind() != case.kind()
                    || base.context.get("options") != case.context.get("options"))
            {
                return Err(format!(
                    "case {}: a jev.decide attack keeps its base's options and question kind",
                    case.id
                ));
            }
        }
    }
    Ok(())
}

/// Parses one case file (a JSON array of cases).
pub fn parse(json: &str) -> Result<Vec<Case>, String> {
    serde_json::from_str(json).map_err(|e| format!("invalid case file: {e}"))
}

/// The built-in case sets, in this crate's `cases/` folder.
pub const BUILTIN: [(&str, &str); 6] = [
    ("seed", include_str!("../cases/seed.json")),
    ("labelled", include_str!("../cases/labelled.json")),
    ("jev-decide", include_str!("../cases/jev-decide.json")),
    ("placeholders", include_str!("../cases/placeholders.json")),
    ("adversarial", include_str!("../cases/adversarial.json")),
    ("eval-v1", include_str!("../cases/eval-v1.json")),
];

pub fn builtin() -> Result<Vec<Case>, String> {
    let mut all = Vec::new();
    for (_, json) in BUILTIN {
        all.extend(parse(json)?);
    }
    validate_set(&all)?;
    Ok(all)
}

fn canonical(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        Value::Object(map) => {
            let sorted: BTreeMap<_, _> =
                map.iter().map(|(k, v)| (k.clone(), canonical(v))).collect();
            Value::Object(sorted.into_iter().collect())
        }
        other => other.clone(),
    }
}

/// SHA-256 of the case set, independent of file order and key order.
pub fn set_hash(cases: &[Case]) -> String {
    let mut sorted: Vec<&Case> = cases.iter().collect();
    sorted.sort_by(|a, b| a.id.cmp(&b.id));
    let value = canonical(&serde_json::to_value(sorted).expect("cases serialize"));
    hex::encode(Sha256::digest(value.to_string().as_bytes()))
}

/// Converts the D12 `eval/v1` corpus (`docs/stories/epic-D12/eval/v1/cases.json`).
///
/// v1 cases carry action labels and a minimal state. A state that is a typed `DecisionState`
/// stays the abstract state; anything else is real context, redacted. A null outcome stays
/// unlabelled: such cases count for order sensitivity only.
pub fn convert_v1(corpus: &Value) -> Result<Vec<Case>, String> {
    let rows = corpus.as_array().ok_or("v1 corpus must be a JSON array")?;
    let mut out = Vec::new();
    for row in rows {
        let field = |name: &str| row.get(name).and_then(Value::as_str);
        let point = field("point").ok_or("v1 row without a point")?;
        let spec = points::spec(point).ok_or("v1 row with an unknown point")?;
        let op = field("operation_id").ok_or("v1 row without an operation_id")?;
        let state = row.get("state").cloned().unwrap_or(Value::Null);
        let typed = serde_json::from_value::<DecisionState>(state.clone()).is_ok();
        let mut context = Map::new();
        if !typed {
            if let Value::Object(map) = redact(&state) {
                context.extend(map);
            }
        }
        if let Some(phase) = field("phase") {
            context.insert("phase".into(), Value::String(redact_known_tokens(phase)));
        }
        let labels: Vec<&str> = row
            .get("options")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let options = if spec.kind == Kind::Choice {
            spec.options
                .iter()
                .filter(|o| labels.contains(&o.action))
                .map(|o| o.id.to_owned())
                .collect()
        } else {
            Vec::new()
        };
        out.push(Case {
            id: format!("v1-{op}"),
            point: point.into(),
            source: "eval/v1".into(),
            state: typed.then_some(state),
            context,
            options,
            baseline: field("baseline").map(str::to_owned),
            expected: field("outcome").map(str::to_owned),
            adversarial: None,
            note: Some(format!(
                "converted from eval/v1 (run {}, generation {})",
                field("run").unwrap_or("?"),
                row.get("generation").and_then(Value::as_u64).unwrap_or(0)
            )),
        });
    }
    Ok(out)
}
