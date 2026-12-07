//! D4-1 — the closed vocabulary of 17 Typed Work Documents, the immutable envelope, the
//! deterministic two-layer validator and the lifecycle state/outcome vocabulary.
//!
//! The wire contract is `@tamma/document-contracts` (read-only, shared with Tamma SaaS):
//! kebab-case type keys, camelCase envelope members, `sha256:` RFC 8785 content digests and
//! stable violation codes. Validation is pure: no clock, I/O, randomness or model.

pub mod examples;
pub mod schemas;
pub mod semantic;
pub mod shape;

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

pub use semantic::ReferenceSets;
pub use shape::Violation;

use crate::canonical::content_digest;
use crate::error::WorkflowError;
use shape::{check, sort_violations, Pointer};

/// Per-type body schema version (`DOCUMENT_BODY_SCHEMA_VERSION`).
pub const DOCUMENT_BODY_SCHEMA_VERSION: u32 = 1;
/// Envelope major version.
pub const ENVELOPE_VERSION: u32 = 1;

macro_rules! document_types {
    ($($variant:ident => $wire:literal),+ $(,)?) => {
        /// The closed 17-member vocabulary. Order is part of the contract.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum DocumentTypeKey { $($variant),+ }

        impl DocumentTypeKey {
            /// Every key in contract order.
            pub const ALL: &'static [DocumentTypeKey] = &[$(DocumentTypeKey::$variant),+];

            /// Canonical kebab-case wire key.
            pub fn wire(self) -> &'static str {
                match self { $(DocumentTypeKey::$variant => $wire),+ }
            }

            /// PascalCase display name.
            pub fn name(self) -> &'static str {
                match self { $(DocumentTypeKey::$variant => stringify!($variant)),+ }
            }
        }
    };
}

document_types! {
    Findings => "findings",
    AmbiguityAssessment => "ambiguity-assessment",
    Clarification => "clarification",
    Decomposition => "decomposition",
    Plan => "plan",
    Design => "design",
    Review => "review",
    TriageDecision => "triage-decision",
    Diagnosis => "diagnosis",
    TestSpec => "test-spec",
    AcceptanceCriteria => "acceptance-criteria",
    BacklogOrdering => "backlog-ordering",
    SprintPlan => "sprint-plan",
    TestPlan => "test-plan",
    ThreatModel => "threat-model",
    UxSpec => "ux-spec",
    Prose => "prose",
}

/// Pinned registry size; changing it requires a conscious contract update.
pub const DOCUMENT_TYPE_COUNT: usize = 17;

impl DocumentTypeKey {
    /// Case-sensitive parse; unknown keys fail with `DOCUMENT.TYPE.UNKNOWN`.
    pub fn parse(raw: &str) -> Result<Self, WorkflowError> {
        Self::ALL
            .iter()
            .copied()
            .find(|k| k.wire() == raw)
            .ok_or_else(|| {
                WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidParams,
                    "DOCUMENT.TYPE.UNKNOWN",
                    format!("unknown document type `{raw}`"),
                )
            })
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|k| *k == self).unwrap_or(0)
    }

    /// The Action Catalog key for accepting this document type.
    pub fn action_key(self) -> String {
        format!("document-type:{}", self.wire())
    }
}

impl fmt::Display for DocumentTypeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.wire())
    }
}

impl FromStr for DocumentTypeKey {
    type Err = WorkflowError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for DocumentTypeKey {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.wire())
    }
}

impl<'de> Deserialize<'de> for DocumentTypeKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        DocumentTypeKey::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Outcome of a deterministic validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationReport {
    pub ok: bool,
    pub violations: Vec<Violation>,
}

impl ValidationReport {
    /// Builds a report from (unsorted) violations.
    pub fn from_violations(mut violations: Vec<Violation>) -> Self {
        sort_violations(&mut violations);
        ValidationReport {
            ok: violations.is_empty(),
            violations,
        }
    }
}

/// The largest plan or test spec Tamma accepts, in bytes of compact JSON. Every later stage gets
/// these two documents whole (`ports::AgentRequest::render_prompt`,
/// `ImplementRequest::render_prompt`), so their size is bounded here, where they are accepted,
/// rather than cut in a prompt.
///
/// The implementer's prompt is the largest. At every cap its main parts are: the requirements
/// (60 KiB, `requirements::stages::MAX_DOCUMENT_BYTES`), the plan and the test spec (48 KiB each),
/// the diagnosis and the open review (32 KiB each, `ImplementRequest::render_prompt`) and the
/// design brief (32 KiB, `ux_design::MAX_BRIEF_BYTES`): 252 KiB, about 65k–85k tokens at 3–4
/// bytes a token. The request, the person's answers and check output come on top, each fenced.
/// That keeps the worst case within about two thirds of a 128k-token context, the smallest
/// Tamma plans for, with room for the code the implementer reads. The largest benchmark plan so
/// far was 21 KB.
///
/// A coding run's step (`devruns::stages::prompt`) gets the same requirements, plan and test
/// spec, the design brief and the review it answers (32 KiB each, `Workflows::work_inputs`):
/// 220 KiB, within the implementer's figure. The two steps that review the change add its diff
/// (48 KiB, `devruns::driver::MAX_DIFF`): 268 KiB, about 70k–90k tokens. The run's notes and
/// documents (20,000 characters each) and Tamma's own test and lint output come on top. Every
/// step starts a fresh session (`ports::step_turn_spec`), so its prompt is all it starts with:
/// it is never piled onto earlier steps' prompts and compacted away.
///
/// This is Tamma's prompt budget, not a wire-contract rule, so [`validate_body`] does not apply
/// it; [`with_prompt_budget`] does.
pub const MAX_PROMPT_DOCUMENT_BYTES: usize = 48 * 1024;

/// The violation for a plan or test spec over [`MAX_PROMPT_DOCUMENT_BYTES`], saying what is too
/// big; `None` for every other document and for one within the bound.
fn prompt_budget_violation(key: DocumentTypeKey, body: &Value) -> Option<Violation> {
    let (code, what) = match key {
        DocumentTypeKey::Plan => ("PLAN.TOO_LARGE", "plan"),
        DocumentTypeKey::TestSpec => ("TEST_SPEC.TOO_LARGE", "test spec"),
        _ => return None,
    };
    let size = body.to_string().len();
    (size > MAX_PROMPT_DOCUMENT_BYTES).then(|| {
        Violation::new(
            code,
            String::new(),
            format!(
                "The {what} is {} KiB; a {what} may be at most {} KiB, because every later step reads it whole. Shorten it: tighter summaries and descriptions, and fewer, larger items.",
                size.div_ceil(1024),
                MAX_PROMPT_DOCUMENT_BYTES / 1024
            ),
            true,
        )
    })
}

/// `report` with the prompt budget applied: a valid plan or test spec over
/// [`MAX_PROMPT_DOCUMENT_BYTES`] becomes invalid. Everything that accepts or validates one goes
/// through this, so validating and registering agree.
pub fn with_prompt_budget(
    report: ValidationReport,
    key: DocumentTypeKey,
    body: &Value,
) -> ValidationReport {
    match prompt_budget_violation(key, body).filter(|_| report.ok) {
        Some(too_large) => ValidationReport::from_violations(vec![too_large]),
        None => report,
    }
}

/// [`with_prompt_budget`] for a contract envelope (its `documentType` and `body`).
pub fn envelope_with_prompt_budget(report: ValidationReport, envelope: &Value) -> ValidationReport {
    match envelope["documentType"]
        .as_str()
        .map(DocumentTypeKey::parse)
    {
        Some(Ok(key)) => with_prompt_budget(report, key, &envelope["body"]),
        _ => report,
    }
}

/// Shape → semantic → caller reference sets, each layer only on a clean previous layer.
pub fn validate_body(key: DocumentTypeKey, body: &Value, refs: &ReferenceSets) -> ValidationReport {
    let mut out = Vec::new();
    check(
        schemas::body_shape(key),
        Some(body),
        &Pointer::root(),
        &mut out,
    );
    if out.is_empty() {
        out = semantic::check_semantics(key, body);
    }
    if out.is_empty() {
        out = semantic::check_external(key, body, refs);
    }
    ValidationReport::from_violations(out)
}

/// Validates a full contract envelope (shape, body semantics, lineage and content digest).
pub fn validate_envelope(input: &Value, refs: &ReferenceSets) -> ValidationReport {
    let root = Pointer::root();
    let Value::Object(map) = input else {
        return ValidationReport::from_violations(vec![Violation::new(
            "SHAPE.INVALID_TYPE",
            String::new(),
            "expected object",
            true,
        )]);
    };
    // Discriminated union on `documentType`.
    let key = match map.get("documentType").and_then(Value::as_str) {
        Some(raw) => match DocumentTypeKey::parse(raw) {
            Ok(k) => k,
            Err(_) => {
                return ValidationReport::from_violations(vec![Violation::new(
                    "SHAPE.INVALID_UNION",
                    "/documentType".into(),
                    "documentType must be one of the 17 wire keys",
                    true,
                )])
            }
        },
        None => {
            return ValidationReport::from_violations(vec![Violation::new(
                "SHAPE.INVALID_UNION",
                "/documentType".into(),
                "documentType must be one of the 17 wire keys",
                true,
            )])
        }
    };
    let mut out = Vec::new();
    let fields = schemas::envelope_fields();
    for f in fields {
        match map.get(f.name) {
            None if !f.required => {}
            v => check(&f.shape, v, &root.key(f.name), &mut out),
        }
    }
    check(
        schemas::body_shape(key),
        map.get("body"),
        &root.key("body"),
        &mut out,
    );
    let mut unknown: Vec<&str> = map
        .keys()
        .map(String::as_str)
        .filter(|k| *k != "documentType" && *k != "body" && !fields.iter().any(|f| f.name == *k))
        .collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        out.push(Violation::new(
            "SHAPE.UNRECOGNIZED_KEYS",
            String::new(),
            format!("unrecognized keys: {}", unknown.join(", ")),
            true,
        ));
    }
    if !out.is_empty() {
        return ValidationReport::from_violations(out);
    }
    let body = map.get("body").unwrap_or(&Value::Null);
    let mut out: Vec<Violation> = semantic::check_semantics(key, body)
        .into_iter()
        .map(|mut v| {
            v.pointer = format!("/body{}", v.pointer);
            v
        })
        .collect();
    let revision = map.get("revision").and_then(Value::as_f64).unwrap_or(1.0);
    match map.get("parentRevision").and_then(Value::as_f64) {
        Some(parent) if parent >= revision => out.push(Violation::new(
            "DOCUMENT.PARENT_REVISION_NOT_OLDER",
            "/parentRevision".into(),
            "parentRevision must be lower than revision",
            true,
        )),
        None if revision > 1.0 => out.push(Violation::new(
            "DOCUMENT.PARENT_REVISION_MISSING",
            "/parentRevision".into(),
            "revisions after the first must name their parent",
            true,
        )),
        _ => {}
    }
    if map.get("contentDigest").and_then(Value::as_str) != Some(content_digest(body).as_str()) {
        out.push(Violation::new(
            "DOCUMENT.CONTENT_DIGEST_MISMATCH",
            "/contentDigest".into(),
            "contentDigest does not match the canonical body",
            false,
        ));
    }
    if out.is_empty() {
        out = semantic::check_external(key, body, refs)
            .into_iter()
            .map(|mut v| {
                v.pointer = format!("/body{}", v.pointer);
                v
            })
            .collect();
    }
    ValidationReport::from_violations(out)
}

/// Producer provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Producer {
    pub role: String,
    pub action: String,
}

/// The immutable contract envelope (`document-envelope.schema.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentEnvelope {
    pub envelope_version: u32,
    pub document_id: String,
    pub document_type: DocumentTypeKey,
    pub lineage_id: String,
    pub revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_revision: Option<u32>,
    pub schema_version: u32,
    pub workflow_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    pub producer: Producer,
    pub input_ids: Vec<String>,
    pub content_digest: String,
    pub created_at: String,
    pub body: Value,
}

impl DocumentEnvelope {
    /// The JSON wire form.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Fields a producer supplies for a new immutable revision; the daemon mints identity and
/// digest.
#[derive(Debug, Clone)]
pub struct NewDocument {
    pub document_type: DocumentTypeKey,
    pub body: Value,
    pub workflow_id: String,
    pub issue_id: String,
    pub repo_id: Option<String>,
    pub producer: Producer,
    pub input_ids: Vec<String>,
}

/// Builds the envelope for `revision` of `lineage_id`.
pub fn mint_envelope(
    doc: &NewDocument,
    document_id: String,
    lineage_id: String,
    revision: u32,
    created_at: String,
) -> DocumentEnvelope {
    DocumentEnvelope {
        envelope_version: ENVELOPE_VERSION,
        document_id,
        document_type: doc.document_type,
        lineage_id,
        revision,
        parent_revision: (revision > 1).then(|| revision - 1),
        schema_version: DOCUMENT_BODY_SCHEMA_VERSION,
        workflow_id: doc.workflow_id.clone(),
        issue_id: Some(doc.issue_id.clone()),
        repo_id: doc.repo_id.clone(),
        producer: doc.producer.clone(),
        input_ids: doc.input_ids.clone(),
        content_digest: content_digest(&doc.body),
        created_at,
        body: doc.body.clone(),
    }
}

/// Lifecycle state of one immutable revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentState {
    Draft,
    Validated,
    Reviewed,
    Accepted,
    Rejected,
    Escalated,
}

impl DocumentState {
    pub const ALL: &'static [DocumentState] = &[
        DocumentState::Draft,
        DocumentState::Validated,
        DocumentState::Reviewed,
        DocumentState::Accepted,
        DocumentState::Rejected,
        DocumentState::Escalated,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DocumentState::Draft => "draft",
            DocumentState::Validated => "validated",
            DocumentState::Reviewed => "reviewed",
            DocumentState::Accepted => "accepted",
            DocumentState::Rejected => "rejected",
            DocumentState::Escalated => "escalated",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|s| s.as_str() == raw)
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            DocumentState::Accepted | DocumentState::Rejected | DocumentState::Escalated
        )
    }

    /// The closed legal-transition table.
    pub fn can_transition(self, to: DocumentState) -> bool {
        use DocumentState as S;
        matches!(
            (self, to),
            (S::Draft, S::Validated | S::Rejected | S::Escalated)
                | (
                    S::Validated,
                    S::Reviewed | S::Accepted | S::Rejected | S::Escalated
                )
                | (S::Reviewed, S::Accepted | S::Rejected | S::Escalated)
                | (S::Escalated, S::Accepted)
        )
    }

    /// Checks a transition, naming both states on failure.
    pub fn transition(self, to: DocumentState) -> Result<DocumentState, WorkflowError> {
        if self.can_transition(to) {
            Ok(to)
        } else {
            Err(WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                "DOCUMENT.STATE.ILLEGAL_TRANSITION",
                format!(
                    "illegal document state transition {} -> {}",
                    self.as_str(),
                    to.as_str()
                ),
            ))
        }
    }
}

/// The closed lifecycle outcomes a stage cannot handle by itself: the four the SaaS contract
/// names, plus `NeedsPerson`, a producer's stop reply (the inputs are not enough, or the work
/// needs a decision only a person can make).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LifecycleOutcome {
    ReviewUndecidable,
    AmbiguityAboveThreshold,
    RoundsExhausted,
    ValidationExhausted,
    NeedsPerson,
}

impl LifecycleOutcome {
    pub const ALL: &'static [LifecycleOutcome] = &[
        LifecycleOutcome::ReviewUndecidable,
        LifecycleOutcome::AmbiguityAboveThreshold,
        LifecycleOutcome::RoundsExhausted,
        LifecycleOutcome::ValidationExhausted,
        LifecycleOutcome::NeedsPerson,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            LifecycleOutcome::ReviewUndecidable => "ReviewUndecidable",
            LifecycleOutcome::AmbiguityAboveThreshold => "AmbiguityAboveThreshold",
            LifecycleOutcome::RoundsExhausted => "RoundsExhausted",
            LifecycleOutcome::ValidationExhausted => "ValidationExhausted",
            LifecycleOutcome::NeedsPerson => "NeedsPerson",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|o| o.as_str() == raw)
    }
}

/// Deterministic prompt contract for `key`, rendered from its schema (stable across runs).
pub fn prompt_contract(key: DocumentTypeKey) -> String {
    let mut out = format!(
        "Produce a `{}` ({}) document body as one JSON object.\n\
         Objects are closed: include only the listed members. Timestamps are RFC 3339 UTC.\n\
         Shape:\n",
        key.wire(),
        key.name()
    );
    render_shape(schemas::body_shape(key), 1, &mut out);
    out.push_str("Deterministic rules: identifiers are unique, references resolve, ranks are contiguous from 1, dependency graphs are acyclic; violations are returned with stable codes for repair.\n");
    if key == DocumentTypeKey::Plan {
        out.push_str(PLAN_CONSTRAINT_RULE);
        out.push('\n');
    }
    out
}

/// How a plan marks a guard: only an entry the plan marks is one, nothing infers it.
pub(crate) const PLAN_CONSTRAINT_RULE: &str = "An acceptanceTests entry whose criterion holds before the change as well (existing files left unchanged, a lint or the whole suite passing) carries `\"constraint\": true`, for example {\"criterion\": \"AC-9\", \"test\": \"ac9_existing_tests_unchanged\", \"constraint\": true}. Its test is a guard: red does not make it fail, and it must pass after green. Every entry without the mark is a test red writes failing.";

fn render_shape(s: &shape::Shape, depth: usize, out: &mut String) {
    use shape::Shape;
    let pad = "  ".repeat(depth);
    if let Shape::Obj(fields) = s {
        for f in fields {
            out.push_str(&format!(
                "{pad}{}{}: {}\n",
                f.name,
                if f.required { "" } else { "?" },
                describe(&f.shape)
            ));
            match &f.shape {
                Shape::Obj(_) => render_shape(&f.shape, depth + 1, out),
                Shape::Arr { item, .. } if matches!(**item, Shape::Obj(_)) => {
                    render_shape(item, depth + 1, out)
                }
                _ => {}
            }
        }
    }
}

fn describe(s: &shape::Shape) -> String {
    use shape::Shape;
    match s {
        Shape::Str {
            min,
            max,
            pattern,
            format,
        } => {
            if format.is_some() {
                "utc-timestamp".into()
            } else if let Some(p) = pattern {
                format!("string /{}/", p.as_str())
            } else if *max == usize::MAX {
                format!("string(len>={min})")
            } else {
                format!("string(len {min}..={max})")
            }
        }
        Shape::Num { min, max, int } => {
            let kind = if *int { "integer" } else { "number" };
            let lo = min.map(|(m, inc)| format!("{}{m}", if inc { ">=" } else { ">" }));
            let hi = max.map(|(m, inc)| format!("{}{m}", if inc { "<=" } else { "<" }));
            match (lo, hi) {
                (Some(l), Some(h)) => format!("{kind}({l}, {h})"),
                (Some(l), None) => format!("{kind}({l})"),
                (None, Some(h)) => format!("{kind}({h})"),
                (None, None) => kind.into(),
            }
        }
        Shape::Bool => "boolean".into(),
        Shape::Enum(opts) => format!("one of {}", opts.join(" | ")),
        Shape::Lit(l) => format!("literal {l:?}"),
        Shape::Arr { item, min, max } => format!("array[{min}..={max}] of {}", describe(item)),
        Shape::Obj(_) => "object".into(),
        Shape::Union(opts) => opts.iter().map(describe).collect::<Vec<_>>().join(" or "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn vocabulary_is_pinned() {
        assert_eq!(DocumentTypeKey::ALL.len(), DOCUMENT_TYPE_COUNT);
        let wires: HashSet<&str> = DocumentTypeKey::ALL.iter().map(|k| k.wire()).collect();
        assert_eq!(wires.len(), DOCUMENT_TYPE_COUNT, "duplicate wire key");
        for k in DocumentTypeKey::ALL {
            assert_eq!(DocumentTypeKey::parse(k.wire()).unwrap(), *k);
            let json = serde_json::to_value(k).unwrap();
            assert_eq!(serde_json::from_value::<DocumentTypeKey>(json).unwrap(), *k);
        }
        let err = DocumentTypeKey::parse("Plan").unwrap_err();
        assert_eq!(err.stable_code(), Some("DOCUMENT.TYPE.UNKNOWN"));
        assert!(DocumentTypeKey::parse("code").is_err());
    }

    #[test]
    fn state_machine_is_closed() {
        use DocumentState as S;
        assert!(S::Draft.transition(S::Validated).is_ok());
        let err = S::Accepted.transition(S::Draft).unwrap_err();
        assert!(err.message.contains("accepted -> draft"));
        for s in S::ALL {
            if s.is_terminal() {
                for &to in S::ALL {
                    assert_eq!(
                        s.can_transition(to),
                        *s == S::Escalated && to == S::Accepted
                    );
                }
            }
        }
        assert_eq!(LifecycleOutcome::ALL.len(), 5);
    }

    #[test]
    fn the_plan_contract_says_how_a_guard_is_marked() {
        let plan = prompt_contract(DocumentTypeKey::Plan);
        assert!(plan.contains(PLAN_CONSTRAINT_RULE), "{plan}");
        assert!(plan.contains("    constraint?: literal "), "{plan}");
        for k in DocumentTypeKey::ALL
            .iter()
            .filter(|k| **k != DocumentTypeKey::Plan)
        {
            assert!(!prompt_contract(*k).contains(PLAN_CONSTRAINT_RULE), "{k:?}");
        }
    }

    #[test]
    fn prompt_contracts_are_deterministic() {
        for k in DocumentTypeKey::ALL {
            let a = prompt_contract(*k);
            assert_eq!(a, prompt_contract(*k));
            assert!(a.contains(k.wire()));
        }
    }
}
