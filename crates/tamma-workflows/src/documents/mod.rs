//! D4-1 — the closed vocabulary of 18 Typed Work Documents, the immutable envelope, the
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
        /// The closed 18-member vocabulary. Order is part of the contract.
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
    WorkBrief => "work-brief",
    Epic => "epic",
    Stories => "stories",
    Nfr => "nfr",
    Components => "components",
}

/// Pinned registry size; changing it requires a conscious contract update.
pub const DOCUMENT_TYPE_COUNT: usize = 22;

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

/// Largest combined `WorkBrief` body Tamma accepts, in bytes of compact JSON (covering the
/// bounded plan and test spec at 48 KiB each, optional 32 KiB design brief, plus findings and
/// ambiguity assessment).
pub const MAX_WORK_BRIEF_BYTES: usize = 192 * 1024;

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

/// Prompt-budget violations for `key` and `body`: per-document 48 KiB cap for `Plan` and
/// `TestSpec`, and both per-part 48 KiB caps (`/plan`, `/testSpec`) and the whole-document
/// [`MAX_WORK_BRIEF_BYTES`] cap for `WorkBrief`.
fn prompt_budget_violations(key: DocumentTypeKey, body: &Value) -> Vec<Violation> {
    if key == DocumentTypeKey::WorkBrief {
        let mut out = Vec::new();
        for (field, subkey) in [
            ("plan", DocumentTypeKey::Plan),
            ("testSpec", DocumentTypeKey::TestSpec),
        ] {
            if let Some(part) = body.get(field) {
                if let Some(v) = prompt_budget_violation(subkey, part) {
                    out.extend(semantic::prefix_violations(field, vec![v]));
                }
            }
        }
        let size = body.to_string().len();
        if size > MAX_WORK_BRIEF_BYTES {
            out.push(Violation::new(
                "WORK_BRIEF.TOO_LARGE",
                String::new(),
                format!(
                    "The work brief is {} KiB; a work brief may be at most {} KiB of JSON. Shorten findings, summaries, and descriptions.",
                    size.div_ceil(1024),
                    MAX_WORK_BRIEF_BYTES / 1024
                ),
                true,
            ));
        }
        return out;
    }
    prompt_budget_violation(key, body).into_iter().collect()
}

/// `report` with the prompt budget applied: a valid plan, test spec, or work brief over its
/// byte budget becomes invalid. Everything that accepts or validates one goes through this, so
/// validating and registering agree.
pub fn with_prompt_budget(
    report: ValidationReport,
    key: DocumentTypeKey,
    body: &Value,
) -> ValidationReport {
    if !report.ok {
        return report;
    }
    let too_large = prompt_budget_violations(key, body);
    if too_large.is_empty() {
        report
    } else {
        ValidationReport::from_violations(too_large)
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

/// Shape → semantic → caller reference sets, each layer only on a clean previous layer; then a
/// body that passes them all but is the prompt's own example, copied, goes back for repair.
pub fn validate_body(key: DocumentTypeKey, body: &Value, refs: &ReferenceSets) -> ValidationReport {
    let mut out = body_violations(key, body, refs);
    if out.is_empty() && body == examples::prompt_example(key) {
        out.push(Violation::new(
            "DOCUMENT.EXAMPLE_COPIED",
            String::new(),
            "This reply is the contract's example body, copied. The example shows the shape only: write this document's own content from the brief and the inputs.",
            true,
        ));
    }
    ValidationReport::from_violations(out)
}

/// The shape, semantic and reference violations of `body`.
pub(crate) fn body_violations(
    key: DocumentTypeKey,
    body: &Value,
    refs: &ReferenceSets,
) -> Vec<Violation> {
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
    out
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
                    "documentType must be one of the 18 wire keys",
                    true,
                )])
            }
        },
        None => {
            return ValidationReport::from_violations(vec![Violation::new(
                "SHAPE.INVALID_UNION",
                "/documentType".into(),
                "documentType must be one of the 18 wire keys",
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
        let mut allowed: Vec<&str> = vec!["documentType", "body"];
        allowed.extend(fields.iter().map(|f| f.name));
        out.push(Violation::new(
            "SHAPE.UNRECOGNIZED_KEYS",
            String::new(),
            format!(
                "unrecognized keys: {} (allowed keys: {})",
                unknown.join(", "),
                allowed.join(", ")
            ),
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
    out.push_str(&shape_rules_summary(key));
    out.push_str(
        "Deterministic rules: a body that breaks one is sent back with the code in brackets.\n",
    );
    for rule in type_rules(key) {
        out.push_str(&format!("- {rule}\n"));
    }
    for advice in type_advice(key) {
        out.push_str(&format!("Advice (not checked): {advice}\n"));
    }
    // A JSON value (string keys, no custom serializer) serialized into memory cannot fail.
    let example =
        serde_json::to_string(examples::prompt_example(key)).expect("a JSON value serializes");
    out.push_str(&format!(
        "Example body that passes every check (it shows the shape only; write your own content, since a reply that copies it is sent back as DOCUMENT.EXAMPLE_COPIED):\n{example}\n"
    ));
    out
}

/// Exact allowed keys, required types, and field/document size limits derived from `key`'s
/// validator schema so first drafts pass `SHAPE.*` checks without repair turns.
pub fn shape_rules_summary(key: DocumentTypeKey) -> String {
    let root = schemas::body_shape(key);
    let mut allowed_objects: Vec<String> = Vec::new();
    let mut size_limits: Vec<String> = Vec::new();
    collect_shape_constraints(root, "root", &mut allowed_objects, &mut size_limits);
    let mut out = String::from("Strict schema limits (checked before semantic rules):\n");
    out.push_str(&format!(
        "- Allowed keys only (SHAPE.UNRECOGNIZED_KEYS; never add unlisted fields such as notes, comments, or extra metadata): {}.\n",
        allowed_objects.join("; ")
    ));
    out.push_str(
        "- Exact field types & required members (SHAPE.INVALID_TYPE): include every member without `?` using its exact JSON type (never omit required fields, never use `null`, and never use a string where an array, object, number, or boolean is required or vice versa).\n",
    );
    if !size_limits.is_empty() {
        out.push_str(&format!(
            "- Exact size & length limits (SHAPE.TOO_BIG / SHAPE.TOO_SMALL; character limits count UTF-16 code units): {}.\n",
            size_limits.join("; ")
        ));
    }
    if matches!(key, DocumentTypeKey::Plan | DocumentTypeKey::TestSpec) {
        let what = match key {
            DocumentTypeKey::Plan => "plan",
            _ => "test spec",
        };
        out.push_str(&format!(
            "- Whole-document JSON size limit: at most {} KiB ({} bytes) of compact JSON for the entire {what}.\n",
            MAX_PROMPT_DOCUMENT_BYTES / 1024,
            MAX_PROMPT_DOCUMENT_BYTES
        ));
    }
    out
}

fn collect_shape_constraints(
    s: &shape::Shape,
    path: &str,
    allowed_objects: &mut Vec<String>,
    size_limits: &mut Vec<String>,
) {
    use shape::Shape;
    match s {
        Shape::Obj(fields) => {
            let keys: Vec<String> = fields
                .iter()
                .map(|f| {
                    if f.required {
                        f.name.to_owned()
                    } else {
                        format!("{}?", f.name)
                    }
                })
                .collect();
            allowed_objects.push(format!("{path}: {{{}}}", keys.join(", ")));
            for f in fields {
                let child = if path == "root" {
                    f.name.to_owned()
                } else {
                    format!("{path}.{}", f.name)
                };
                collect_shape_constraints(&f.shape, &child, allowed_objects, size_limits);
            }
        }
        Shape::Arr { item, min, max } => {
            size_limits.push(format!("{path}: {min}..={max} items"));
            let elem_path = format!("{path}[]");
            collect_shape_constraints(item, &elem_path, allowed_objects, size_limits);
        }
        Shape::Str {
            min,
            max,
            pattern,
            format,
        } => {
            if format.is_none() && *max != usize::MAX {
                if pattern.is_some() {
                    size_limits.push(format!("{path}: {min}..={max} chars"));
                } else {
                    size_limits.push(format!("{path}: max {max} chars (min {min})"));
                }
            }
        }
        Shape::Num { min, max, int } => {
            if min.is_some() || max.is_some() {
                let kind = if *int { "int" } else { "num" };
                let lo = min.map(|(m, inc)| format!("{}{m}", if inc { ">=" } else { ">" }));
                let hi = max.map(|(m, inc)| format!("{}{m}", if inc { "<=" } else { "<" }));
                let range = match (lo, hi) {
                    (Some(l), Some(h)) => format!("{l}, {h}"),
                    (Some(l), None) => l,
                    (None, Some(h)) => h,
                    (None, None) => String::new(),
                };
                size_limits.push(format!("{path}: {kind}({range})"));
            }
        }
        Shape::Union(opts) => {
            for opt in opts {
                collect_shape_constraints(opt, path, allowed_objects, size_limits);
            }
        }
        Shape::Bool | Shape::Enum(_) | Shape::Lit(_) => {}
    }
}

/// Exact schema constraint hint for a repair turn at `(code, pointer)`, when `key`'s schema
/// defines a concrete bound, allowed-key set, or expected type at `pointer`.
pub fn repair_pointer_hint(key: DocumentTypeKey, code: &str, pointer: &str) -> Option<String> {
    if matches!(code, "PLAN.TOO_LARGE" | "TEST_SPEC.TOO_LARGE") {
        return Some(format!(
            "compact JSON body must be at most {} KiB ({} bytes)",
            MAX_PROMPT_DOCUMENT_BYTES / 1024,
            MAX_PROMPT_DOCUMENT_BYTES
        ));
    }
    if !code.starts_with("SHAPE.") {
        return None;
    }
    let node = shape::shape_at(schemas::body_shape(key), pointer)?;
    match (code, node) {
        ("SHAPE.UNRECOGNIZED_KEYS", shape::Shape::Obj(fields)) => {
            let keys: Vec<String> = fields
                .iter()
                .map(|f| {
                    if f.required {
                        f.name.to_owned()
                    } else {
                        format!("{}?", f.name)
                    }
                })
                .collect();
            Some(format!(
                "allowed keys at `{}`: {} (remove every unlisted key)",
                if pointer.is_empty() { "/" } else { pointer },
                keys.join(", ")
            ))
        }
        _ => Some(format!(
            "expected {} at `{}`",
            shape::expected_summary(node),
            if pointer.is_empty() { "/" } else { pointer }
        )),
    }
}

/// The rules for a task graph (`tasks[].id`, `tasks[].dependsOn`), with `prefix`'s codes.
fn task_graph_rules(prefix: &str) -> Vec<String> {
    vec![
        format!("Task ids are unique ({prefix}.DUPLICATE_TASK_ID)."),
        format!("Every dependsOn entry is the id of a listed task ({prefix}.UNRESOLVED_DEPENDENCY), never the task's own id ({prefix}.SELF_DEPENDENCY)."),
        format!("Dependencies form no cycle: no task depends on itself through other tasks ({prefix}.DEPENDENCY_CYCLE)."),
    ]
}

/// The size rule for a document every later step reads whole, with its code.
fn size_rule(what: &str, code: &str) -> String {
    format!(
        "The whole {what} is at most {} KiB of JSON, because every later step reads it whole ({code}).",
        MAX_PROMPT_DOCUMENT_BYTES / 1024
    )
}

/// The checks a body must pass beyond its shape, each with the code it is sent back with,
/// stated before the first draft so that draft passes them instead of coming back for a
/// repair turn.
fn type_rules(key: DocumentTypeKey) -> Vec<String> {
    use DocumentTypeKey as K;
    let fixed: &[&str] = match key {
        K::Findings => &[
            "Evidence ids are unique (FINDINGS.DUPLICATE_EVIDENCE_ID), and so are finding ids (FINDINGS.DUPLICATE_FINDING_ID).",
            "Ranks are 1, 2, 3, … in list order (FINDINGS.RANK_NOT_CONTIGUOUS).",
            "Scores must be non-increasing by rank: rank 1 has the highest score and each later rank scores the same as or lower than the rank before it. Sort the findings by score first, then number the ranks 1, 2, 3, …; rank 9 at 0.45 followed by rank 10 at 0.6 is sent back (FINDINGS.RANKING_UNSTABLE).",
            "Every evidenceIds entry is the id of an item in evidence (FINDINGS.UNRESOLVED_EVIDENCE).",
        ],
        K::AmbiguityAssessment => &[
            "Ambiguity ids are unique (AMBIGUITY.DUPLICATE_ID).",
            "recommendation is never proceed while score is above threshold (AMBIGUITY.PROCEED_ABOVE_THRESHOLD).",
        ],
        K::Clarification => &[
            "Question ids are unique (CLARIFICATION.DUPLICATE_QUESTION_ID).",
            "A choice question has at least two options (CLARIFICATION.CHOICE_NEEDS_OPTIONS); any other question has no options member (CLARIFICATION.OPTIONS_NOT_ALLOWED).",
            "Every resolution answer's questionId is a listed question (CLARIFICATION.UNRESOLVED_QUESTION), answered once (CLARIFICATION.DUPLICATE_ANSWER).",
        ],
        K::Design => &[
            "Alternative ids are unique (DESIGN.DUPLICATE_ALTERNATIVE_ID).",
            "Every alternative lists at least one pro or con in tradeoffs (DESIGN.TRADEOFFS_MISSING).",
            "recommendation.alternativeId is the id of a listed alternative (DESIGN.RECOMMENDATION_UNRESOLVED).",
        ],
        K::Review => &[
            "`subject` is the review subject given below (`kind:id@revision`) as {\"kind\", \"id\", \"revision\"}: a subject that is not one under review (REVIEW.UNRESOLVED_SUBJECT) or not exactly this one (REVIEW.SUBJECT_MISMATCH) is sent back.",
            "`verdict` is approve, request_changes or reject, and never approve while an issue is blocking (REVIEW.BLOCKING_ISSUE_APPROVED). `summary` is one string.",
            "Each issue has id, severity, category, description and proposedAction, and may have location {\"kind\": \"file\", \"ref\": \"path/from/repo/root\", \"lines\": {\"start\": 12, \"end\": 12}}. No other members. Issue ids are unique (REVIEW.DUPLICATE_ISSUE_ID).",
            "An issue a plan revision answered in addressedComments is dropped when the answer holds; to keep it open, start its description with \"still open:\" and say why the answer does not fix it (REVIEW.ANSWERED_ISSUE_REPEATED).",
            "An empty reply, or one that is not a review of this subject, is sent back (REVIEW.INVALID).",
        ],
        K::TriageDecision => &[
            "A duplicate disposition names the original in duplicateOf (TRIAGE.DUPLICATE_REFERENCE_MISSING); any other disposition has no duplicateOf (TRIAGE.DUPLICATE_REFERENCE_UNEXPECTED).",
        ],
        K::Diagnosis => &[
            "Hypothesis ids are unique (DIAGNOSIS.DUPLICATE_HYPOTHESIS_ID).",
            "Ranks are 1, 2, 3, … in list order (DIAGNOSIS.RANK_NOT_CONTIGUOUS).",
            "Confidence must be non-increasing by rank: rank 1 has the highest confidence and each later rank has the same or lower confidence than the rank before it. Sort the hypotheses by confidence first, then number the ranks (DIAGNOSIS.RANKING_UNSTABLE).",
        ],
        K::TestSpec => &[
            "Case ids are unique (TEST_SPEC.DUPLICATE_CASE_ID).",
            "Every case's taskId is a task of the plan (TEST_SPEC.UNKNOWN_TASK).",
            "Never mark an asked item out of scope or not supported (ASKED.ITEM_CONTRADICTED).",
            "Copy every exact/quoted string from the person's request or acceptance criteria character for character (the exact same spaces, quotes, arrows, and symbols), and assert it strictly in tests with no normalising, trimming, or loose matching (ASKED.EXACT_STRING_CHANGED).",
        ],
        K::AcceptanceCriteria => &[
            "Criterion ids are unique (ACCEPTANCE.DUPLICATE_CRITERION_ID).",
            "Every requirementRef is a requirement of the input (ACCEPTANCE.UNKNOWN_REQUIREMENT).",
        ],
        K::BacklogOrdering => &[
            "Item ids are unique (BACKLOG.DUPLICATE_ITEM_ID).",
            "Positions are 1, 2, 3, … in list order (BACKLOG.POSITION_NOT_CONTIGUOUS).",
            "Every prerequisite is a listed item (BACKLOG.UNRESOLVED_PREREQUISITE) placed before the item that needs it (BACKLOG.PREREQUISITE_AFTER_DEPENDENT).",
        ],
        K::SprintPlan => &[
            "Each task is assigned once (SPRINT.TASK_ASSIGNED_TWICE).",
            "The assignments' estimateHours add up to at most capacityHours (SPRINT.OVER_CAPACITY).",
            "Every dependency's taskId is an assigned task, and its dependsOn is an assigned or carried-over task (SPRINT.UNRESOLVED_DEPENDENCY).",
            "Carryover comes from an earlier sprint: its fromSprintId is never this sprintId (SPRINT.CARRYOVER_FROM_SELF).",
        ],
        K::TestPlan => &[
            "Risk ids are unique (TEST_PLAN.DUPLICATE_RISK_ID), and so are case ids (TEST_PLAN.DUPLICATE_CASE_ID).",
            "A covers entry of kind risk names a listed risk (TEST_PLAN.UNRESOLVED_RISK); one of kind criterion names an acceptance criterion of the input (TEST_PLAN.UNKNOWN_CRITERION).",
        ],
        K::ThreatModel => &[
            "Asset ids (THREAT_MODEL.DUPLICATE_ASSET_ID), boundary ids (THREAT_MODEL.DUPLICATE_BOUNDARY_ID) and threat ids (THREAT_MODEL.DUPLICATE_THREAT_ID) are unique.",
            "Every assetRefs entry is a listed asset (THREAT_MODEL.UNRESOLVED_ASSET) and every boundaryRefs entry a listed boundary (THREAT_MODEL.UNRESOLVED_BOUNDARY); each threat names at least one of them (THREAT_MODEL.THREAT_UNANCHORED).",
            "Each threat has at least one mitigation or a riskDecision (THREAT_MODEL.UNMITIGATED).",
        ],
        K::UxSpec => &[
            "Screen ids (UX_SPEC.DUPLICATE_SCREEN_ID), flow ids (UX_SPEC.DUPLICATE_FLOW_ID) and checkableItems ids (UX_SPEC.DUPLICATE_CHECK_ID) are unique.",
            "Every flow step's screenId and every checkableItems screenId is a listed screen (UX_SPEC.UNKNOWN_SCREEN).",
            "Never mark an asked item out of scope or not supported (ASKED.ITEM_CONTRADICTED).",
            "Copy every exact/quoted string from the person's request or acceptance criteria character for character (the exact same spaces, quotes, arrows, and symbols) without reformatting (ASKED.EXACT_STRING_CHANGED).",
        ],
        K::Prose => &["body has text, not only whitespace (PROSE.BODY_BLANK)."],
        K::Epic => &[
            "slug is lower-case words joined by single hyphens (it names the epic's files).",
            "No item is both in inScope and outOfScope (EPIC.SCOPE_OVERLAP).",
            "touchesUi is true when the epic adds or changes anything a person sees or uses on screen.",
        ],
        K::Stories => &[
            "Story ids (STORIES.DUPLICATE_STORY_ID) and slugs (STORIES.DUPLICATE_SLUG) are unique; a slug is lower-case words joined by single hyphens (it names the story's file).",
            "Every story has at least one acceptance criterion; criterion ids (AC-1, AC-2, …) are unique within the story (STORIES.DUPLICATE_CRITERION_ID).",
            "Every dependsOn entry is the id of a listed story (STORIES.UNRESOLVED_DEPENDENCY), never the story's own id (STORIES.SELF_DEPENDENCY), and dependencies form no cycle (STORIES.DEPENDENCY_CYCLE).",
        ],
        K::Nfr => &[
            "Every requirement is measurable: a metric, a comparator, a numeric target with its unit, and how it is measured. Never a requirement without a number.",
            "Requirement ids (NFR-1, NFR-2, …) are unique (NFR.DUPLICATE_ID).",
            "A target in % is between 0 and 100 (NFR.TARGET_OUT_OF_RANGE).",
            "Every storyIds entry is the id of an accepted story (NFR.UNKNOWN_STORY).",
        ],
        K::Components => &[
            "Component ids (COMPONENTS.DUPLICATE_ID) and slugs (COMPONENTS.DUPLICATE_SLUG) are unique; a slug is lower-case words joined by single hyphens (it names the component's file).",
            "Each component states its responsibility, its interfaces (names unique within it, COMPONENTS.DUPLICATE_INTERFACE), the data it owns and its dependencies.",
            "Every dependsOn entry is the id of a listed component (COMPONENTS.UNRESOLVED_DEPENDENCY), never its own id (COMPONENTS.SELF_DEPENDENCY); outside systems go in externalDependencies.",
            "storyIds name accepted stories (COMPONENTS.UNKNOWN_STORY) and nfrIds accepted NFRs (COMPONENTS.UNKNOWN_NFR); every story (COMPONENTS.STORY_UNCOVERED) and every NFR (COMPONENTS.NFR_UNCOVERED) is served by at least one component.",
        ],
        K::WorkBrief => &[
            "findings, ambiguity, plan and testSpec are required objects; ux is required whenever plan.tasks[].files touches frontend files (WORK_BRIEF.UX_MISSING).",
            "Each part follows the same rules as its standalone document (findings, ambiguity-assessment, plan, test-spec and ux-spec), with pointers prefixed (/findings/..., /ambiguity/..., /plan/..., /testSpec/..., /ux/...).",
            "Every testSpec.cases[].taskId names a task id in plan.tasks (TEST_SPEC.UNKNOWN_TASK).",
            "When approved requirements have acceptance criteria, plan.acceptanceTests names a test carrying each criterion id (PLAN.ACCEPTANCE_TEST_MISSING, PLAN.ACCEPTANCE_TEST_UNNAMED, PLAN.UNKNOWN_CRITERION).",
            "plan delivers every asked item; testSpec and ux keep every asked exact string byte for byte; none calls an asked item out of scope or not supported.",
            "If ambiguity.recommendation is \"clarify\" or \"escalate\", Tamma opens a clarification card for the person before continuing.",
        ],
        K::Decomposition | K::Plan => &[],
    };
    let mut rules: Vec<String> = fixed.iter().map(|rule| (*rule).to_owned()).collect();
    match key {
        K::Decomposition => rules.extend(task_graph_rules("DECOMPOSITION")),
        K::Plan => {
            rules.extend(task_graph_rules("PLAN"));
            rules.extend([
                "When the approved requirements have acceptance criteria, acceptanceTests has one entry per criterion, {\"criterion\": \"AC-1\", \"test\": \"ac1_…\"}, and each test name carries its criterion's id. That holds for a criterion a command checks too (the whole suite passes, lint passes): name a test for it (`ac9_full_suite_passes`); an entry that names only a command (\"npm test: …\") is sent back (PLAN.ACCEPTANCE_TEST_UNNAMED).".to_owned(),
                "Every acceptance criterion has an entry: a criterion with none is sent back (PLAN.ACCEPTANCE_TEST_MISSING). Every entry's criterion is an id the approved requirements list, written as they write it (AC-3): an entry for a criterion they do not have is sent back (PLAN.UNKNOWN_CRITERION).".to_owned(),
                "Deliver every live asked item by naming its id (`ASK-n`) or an acceptance criterion that lists it (ASKED.ITEM_MISSING), and never say an asked item is out of scope, deferred, or not supported: only the person drops an asked item (ASKED.ITEM_CONTRADICTED).".to_owned(),
                "A revision answers each blocking or major issue of the review that asked for it in addressedComments, with a response starting \"fixed:\" (how the plan changed) or \"out of scope:\" (why the request does not include it) (PLAN.REVIEW_ISSUE_UNADDRESSED).".to_owned(),
                size_rule("plan", "PLAN.TOO_LARGE"),
            ]);
        }
        K::TestSpec => rules.push(size_rule("test spec", "TEST_SPEC.TOO_LARGE")),
        K::WorkBrief => {
            rules.push(size_rule("plan", "PLAN.TOO_LARGE"));
            rules.push(size_rule("test spec", "TEST_SPEC.TOO_LARGE"));
            rules.push(format!(
                "The whole work brief is at most {} KiB of JSON (WORK_BRIEF.TOO_LARGE).",
                MAX_WORK_BRIEF_BYTES / 1024
            ));
        }
        _ => {}
    }
    rules
}

const TEST_SPEC_EDGE_ADVICE: &str = "Cover each task's edge cases, including items changed by the same operation conflicting with each other: when one operation changes several items at once, add a case where the changed items clash with one another, not only with items it leaves alone (a series move whose moved bookings overlap each other).";

/// Guidance for a better document that no check enforces, kept apart from the rules.
fn type_advice(key: DocumentTypeKey) -> &'static [&'static str] {
    match key {
        // Nothing checks the mark, so it is advice; red and green read it.
        DocumentTypeKey::Plan => &[PLAN_CONSTRAINT_RULE],
        DocumentTypeKey::TestSpec => &[TEST_SPEC_EDGE_ADVICE],
        DocumentTypeKey::WorkBrief => &[PLAN_CONSTRAINT_RULE, TEST_SPEC_EDGE_ADVICE],
        _ => &[],
    }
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
        Shape::Lit(l) => format!("literal {}", l.json()),
        Shape::Arr { item, min, max } => format!("array[{min}..={max}] of {}", describe(item)),
        Shape::Obj(_) => "object".into(),
        // Each option in full: "object or object" named no member to write.
        Shape::Union(opts) => opts.iter().map(inline).collect::<Vec<_>>().join(" or "),
    }
}

/// A shape on one line, an object with its members (`render_shape` puts an object member's
/// members on the lines below it; a union option has no line of its own).
fn inline(s: &shape::Shape) -> String {
    match s {
        shape::Shape::Obj(fields) => {
            let members: Vec<String> = fields
                .iter()
                .map(|f| {
                    format!(
                        "{}{}: {}",
                        f.name,
                        if f.required { "" } else { "?" },
                        inline(&f.shape)
                    )
                })
                .collect();
            format!("{{{}}}", members.join(", "))
        }
        _ => describe(s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashSet;

    fn codes(key: DocumentTypeKey, body: &Value) -> Vec<String> {
        validate_body(key, body, &ReferenceSets::default())
            .violations
            .into_iter()
            .map(|v| v.code)
            .collect()
    }

    /// The spec flow's kinds: their fixtures pass, their invalid fixtures are sent back with
    /// the stated code, and each story rule sends a body back.
    #[test]
    fn epic_and_stories_check_what_their_files_are_named_and_built_from() {
        use DocumentTypeKey as K;
        for key in [K::Epic, K::Stories] {
            assert!(
                codes(key, &examples::valid_example(key)).is_empty(),
                "{key}"
            );
            let (bad, code) = examples::invalid_example(key);
            assert!(codes(key, &bad).contains(&code), "{key}: {code}");
        }
        let mut epic = examples::valid_example(K::Epic);
        epic["slug"] = json!("Invoice Export");
        assert!(codes(K::Epic, &epic).contains(&"SHAPE.INVALID_FORMAT".to_owned()));
        let mut stories = examples::valid_example(K::Stories);
        let criterion = stories["stories"][1]["acceptanceCriteria"][0].clone();
        stories["stories"][1]["slug"] = json!("export-csv");
        stories["stories"][1]["acceptanceCriteria"] = json!([criterion, criterion]);
        stories["stories"][0]["dependsOn"] = json!(["S2"]);
        let found = codes(K::Stories, &stories);
        for code in [
            "STORIES.DUPLICATE_SLUG",
            "STORIES.DUPLICATE_CRITERION_ID",
            "STORIES.DEPENDENCY_CYCLE",
        ] {
            assert!(found.contains(&code.to_owned()), "{code} in {found:?}");
        }
        stories["stories"][0]["dependsOn"] = json!(["S1"]);
        assert!(codes(K::Stories, &stories).contains(&"STORIES.SELF_DEPENDENCY".to_owned()));
        let mut empty = examples::valid_example(K::Stories);
        empty["stories"][0]["acceptanceCriteria"] = json!([]);
        assert!(
            !codes(K::Stories, &empty).is_empty(),
            "a story without criteria"
        );
    }

    /// The design flow's kinds: an NFR is measurable or it is sent back, a component names
    /// only listed components, and both link to the accepted stories (and NFRs) they serve.
    #[test]
    fn nfrs_are_measurable_and_components_cover_the_stories_and_nfrs() {
        use DocumentTypeKey as K;
        for key in [K::Nfr, K::Components] {
            assert!(
                codes(key, &examples::valid_example(key)).is_empty(),
                "{key}"
            );
            let (bad, code) = examples::invalid_example(key);
            assert!(codes(key, &bad).contains(&code), "{key}: {code}");
        }
        let mut nfr = examples::valid_example(K::Nfr);
        nfr["requirements"][0]["target"] = json!("fast");
        assert!(codes(K::Nfr, &nfr).contains(&"SHAPE.INVALID_TYPE".to_owned()));
        let mut nfr = examples::valid_example(K::Nfr);
        nfr["requirements"][1]["target"] = json!(120);
        assert!(codes(K::Nfr, &nfr).contains(&"NFR.TARGET_OUT_OF_RANGE".to_owned()));

        let mut comps = examples::valid_example(K::Components);
        comps["components"][1]["slug"] = json!("invoice-exporter");
        comps["components"][1]["dependsOn"] = json!(["C2"]);
        let iface = comps["components"][0]["interfaces"][0].clone();
        comps["components"][0]["interfaces"] = json!([iface, iface]);
        let found = codes(K::Components, &comps);
        for code in [
            "COMPONENTS.DUPLICATE_SLUG",
            "COMPONENTS.SELF_DEPENDENCY",
            "COMPONENTS.DUPLICATE_INTERFACE",
        ] {
            assert!(found.contains(&code.to_owned()), "{code} in {found:?}");
        }

        // Cross-checks against the accepted stories and NFRs.
        let stories = examples::valid_example(K::Stories);
        let nfrs = examples::valid_example(K::Nfr);
        let inputs = [(K::Stories, &stories), (K::Nfr, &nfrs)];
        let cross = |key, body: &Value| -> Vec<String> {
            semantic::cross_check(key, body, &inputs)
                .into_iter()
                .map(|v| v.code)
                .collect()
        };
        assert!(cross(K::Nfr, &nfrs).is_empty());
        assert!(cross(K::Components, &examples::valid_example(K::Components)).is_empty());
        let mut unknown = examples::valid_example(K::Nfr);
        unknown["requirements"][0]["storyIds"] = json!(["S9"]);
        assert_eq!(cross(K::Nfr, &unknown), ["NFR.UNKNOWN_STORY"]);
        let mut gaps = examples::valid_example(K::Components);
        gaps["components"][0]["storyIds"] = json!(["S1", "S9"]);
        gaps["components"][1]["storyIds"] = json!([]);
        gaps["components"][1]["nfrIds"] = json!(["NFR-7"]);
        let found = cross(K::Components, &gaps);
        for code in [
            "COMPONENTS.UNKNOWN_STORY",
            "COMPONENTS.UNKNOWN_NFR",
            "COMPONENTS.STORY_UNCOVERED",
            "COMPONENTS.NFR_UNCOVERED",
        ] {
            assert!(found.contains(&code.to_owned()), "{code} in {found:?}");
        }
        // Without the accepted stories (a body checked on its own), nothing is cross-checked.
        assert!(semantic::cross_check(K::Components, &gaps, &[]).is_empty());
    }

    /// Every document type's prompt carries an example body, and that example, sent back as a
    /// first attempt, passes the shape and semantic checks.
    #[test]
    fn each_prompt_example_passes_as_a_first_attempt() {
        const LEAD: &str = "Example body that passes every check (it shows the shape only; write your own content, since a reply that copies it is sent back as DOCUMENT.EXAMPLE_COPIED):\n";
        for k in DocumentTypeKey::ALL {
            let contract = prompt_contract(*k);
            let (_, rest) = contract
                .split_once(LEAD)
                .unwrap_or_else(|| panic!("{k}: no example"));
            let example: Value =
                serde_json::from_str(rest.trim()).unwrap_or_else(|e| panic!("{k}: {e}"));
            // It passes every check; copied as it is, it would be sent back as a copy.
            let violations = body_violations(*k, &example, &ReferenceSets::default());
            assert!(violations.is_empty(), "{k}: {violations:?}");
            // A ranked example shows more than one rank, with scores that fall.
            let ranked = match k {
                DocumentTypeKey::Findings => Some(("findings", "score")),
                DocumentTypeKey::Diagnosis => Some(("hypotheses", "confidence")),
                _ => None,
            };
            if let Some((list, score)) = ranked {
                let scores: Vec<f64> = example[list]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x[score].as_f64().unwrap())
                    .collect();
                assert!(scores.len() >= 2, "{k}: {scores:?}");
                assert!(scores.windows(2).all(|w| w[1] < w[0]), "{k}: {scores:?}");
            }
        }
    }

    /// Every code a validator sends a document back with is stated in that type's contract, so
    /// a first draft can pass every check instead of learning one per repair turn. The codes
    /// are read from the validators' own source (outside their tests): a check added later
    /// without a stated rule fails here.
    #[test]
    fn every_validator_code_is_stated_in_its_type_contract() {
        use DocumentTypeKey as K;
        let prefixes = [
            ("FINDINGS", K::Findings),
            ("AMBIGUITY", K::AmbiguityAssessment),
            ("CLARIFICATION", K::Clarification),
            ("DECOMPOSITION", K::Decomposition),
            ("PLAN", K::Plan),
            ("DESIGN", K::Design),
            ("REVIEW", K::Review),
            ("TRIAGE", K::TriageDecision),
            ("DIAGNOSIS", K::Diagnosis),
            ("TEST_SPEC", K::TestSpec),
            ("ACCEPTANCE", K::AcceptanceCriteria),
            ("BACKLOG", K::BacklogOrdering),
            ("SPRINT", K::SprintPlan),
            ("TEST_PLAN", K::TestPlan),
            ("THREAT_MODEL", K::ThreatModel),
            ("UX_SPEC", K::UxSpec),
            ("PROSE", K::Prose),
        ];
        let sources = [
            include_str!("semantic.rs"),
            include_str!("mod.rs"),
            include_str!("../done_gates.rs"),
            include_str!("../lifecycle.rs"),
        ];
        let literal = regex::Regex::new(r#""(\{prefix\}|[A-Z_]+)\.([A-Z_]+)""#).unwrap();
        let mut codes: Vec<(K, String)> = Vec::new();
        for source in sources {
            let checks = source.split("#[cfg(test)]").next().unwrap();
            for found in literal.captures_iter(checks) {
                let (prefix, name) = (&found[1], &found[2]);
                // `task_graph` builds its codes from the prefix of the type it checks.
                let expanded: Vec<&str> = if prefix == "{prefix}" {
                    vec!["DECOMPOSITION", "PLAN"]
                } else {
                    vec![prefix]
                };
                for prefix in expanded {
                    if let Some((_, key)) = prefixes.iter().find(|(p, _)| *p == prefix) {
                        codes.push((*key, format!("{prefix}.{name}")));
                    }
                }
            }
        }
        codes.sort_by(|a, b| (a.0.wire(), &a.1).cmp(&(b.0.wire(), &b.1)));
        codes.dedup();
        // Every type with checks beyond its shape is covered, and the codes a reviewer listed
        // as unstated are among those read.
        for code in [
            "SPRINT.OVER_CAPACITY",
            "THREAT_MODEL.UNMITIGATED",
            "PLAN.DEPENDENCY_CYCLE",
            "PLAN.TOO_LARGE",
            "REVIEW.ANSWERED_ISSUE_REPEATED",
            "PROSE.BODY_BLANK",
        ] {
            assert!(codes.iter().any(|(_, c)| c == code), "{code}: {codes:?}");
        }
        assert!(codes.len() > 60, "{}", codes.len());
        let unstated: Vec<&(K, String)> = codes
            .iter()
            .filter(|(key, code)| !prompt_contract(*key).contains(&format!("({code})")))
            .collect();
        assert!(unstated.is_empty(), "{unstated:?}");
        // Advice no check enforces is not listed among the deterministic rules.
        let spec = prompt_contract(K::TestSpec);
        let rules = &spec[spec.find("Deterministic rules").unwrap()..spec.find("Advice").unwrap()];
        assert!(!rules.contains("Cover each task's edge cases"), "{spec}");
    }

    /// The checks that sent gridcalc-sort's first drafts back are stated in their prompts.
    #[test]
    fn prompts_state_the_rules_their_first_drafts_broke() {
        for (k, rule) in [
            (DocumentTypeKey::Findings, "FINDINGS.RANKING_UNSTABLE"),
            (
                DocumentTypeKey::Findings,
                "Scores must be non-increasing by rank",
            ),
            (
                DocumentTypeKey::Diagnosis,
                "Confidence must be non-increasing by rank",
            ),
            (DocumentTypeKey::Diagnosis, "DIAGNOSIS.RANKING_UNSTABLE"),
            (DocumentTypeKey::Plan, "PLAN.ACCEPTANCE_TEST_UNNAMED"),
            (
                DocumentTypeKey::TestSpec,
                "items changed by the same operation conflicting with each other",
            ),
            (DocumentTypeKey::Plan, "PLAN.ACCEPTANCE_TEST_MISSING"),
            (DocumentTypeKey::Plan, "PLAN.UNKNOWN_CRITERION"),
            (DocumentTypeKey::Review, "REVIEW.BLOCKING_ISSUE_APPROVED"),
            (DocumentTypeKey::Review, "`summary` is one string"),
        ] {
            assert!(prompt_contract(k).contains(rule), "{k}: {rule}");
        }
        // The diff review's first drafts used its guidance's shape: its prompt maps it.
        let review = diff_review_prompt();
        for rule in [
            "summary.text → summary",
            "filesReviewed and issuesBySeverity are dropped wherever they are",
            "\"12\" → {\"start\": 12, \"end\": 12}",
            "decision APPROVE or approve → verdict approve",
        ] {
            assert!(review.contains(rule), "review: {rule}");
        }
    }

    /// The diff review's prompt as a step composes it: the pinned `code-review.md` guidance
    /// and the review contract with the mapping that guidance needs.
    fn diff_review_prompt() -> String {
        let guidance = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tamma-threads/prompts/roles/senior_developer/code-review.md"),
        )
        .unwrap();
        let mut request: crate::ports::AgentRequest = serde_json::from_value(serde_json::json!({
            "op_id": "op", "workflow_id": "wf", "project_id": "p", "issue_id": "i",
            "role": "reviewer", "action": "review-diff", "document_type": "review", "brief": "b",
            "inputs": [], "attempt": 0, "round": 0
        }))
        .unwrap();
        request.role_prompt = Some(guidance);
        request.render_prompt()
    }

    /// The roombook-move diff review (Sonnet) as it replied: the `code-review.md` shape. Every
    /// difference from the review contract is a violation the contract's rules now name.
    /// A local review round can only carry `blocking`, `major`, `minor` or `nit`; the cloud
    /// reviewer's `suggestion` and `style` never reach a local completion check.
    #[test]
    fn a_local_review_rejects_any_severity_outside_its_four() {
        let review = |severity: &str| {
            serde_json::json!({
                "subject": {"kind": "diff", "id": "d1", "revision": "r1"},
                "verdict": "request_changes",
                "summary": "Checked the sort.",
                "issues": [{"id": "R1", "severity": severity, "category": "style",
                    "description": "Rename the helper.", "proposedAction": "Rename it."}]
            })
        };
        let at = |severity: &str| -> Vec<(String, String)> {
            validate_body(
                DocumentTypeKey::Review,
                &review(severity),
                &ReferenceSets::default(),
            )
            .violations
            .into_iter()
            .map(|v| (v.code, v.pointer))
            .collect()
        };
        for allowed in ["blocking", "major", "minor", "nit"] {
            assert_eq!(at(allowed), [], "{allowed}");
        }
        for other in ["style", "suggestion", "Minor", " nit"] {
            assert_eq!(
                at(other),
                [(
                    "SHAPE.INVALID_VALUE".to_owned(),
                    "/issues/0/severity".to_owned()
                )],
                "{other}"
            );
        }
    }

    #[test]
    fn the_roombook_review_reply_breaks_only_rules_the_contract_states() {
        let reply = serde_json::json!({
            "issues": [
                {"category": "convention", "file": "src/ics.js", "fix": "Store a movedAt and use it for DTSTAMP.",
                    "issue": "The feed bumps SEQUENCE on a move but DTSTAMP stays the booking time.", "line": "57", "severity": "minor"},
                {"category": "bug", "file": "src/store.js", "fix": "Check the moved bookings against each other.",
                    "issue": "A series move skips every moved id in the clash check.", "line": "130", "severity": "major"}
            ],
            "summary": {"decision": "APPROVE", "text": "Checked the move, the feed and the tests."}
        });
        let report = validate_body(DocumentTypeKey::Review, &reply, &ReferenceSets::default());
        let at: Vec<(&str, &str)> = report
            .violations
            .iter()
            .map(|v| (v.code.as_str(), v.pointer.as_str()))
            .collect();
        for expected in [
            ("SHAPE.UNRECOGNIZED_KEYS", "/issues/0"),
            ("SHAPE.INVALID_VALUE", "/issues/0/category"),
            ("SHAPE.INVALID_VALUE", "/issues/1/category"),
            ("SHAPE.INVALID_TYPE", "/summary"),
        ] {
            assert!(at.contains(&expected), "{expected:?} in {at:?}");
        }
        let contract = diff_review_prompt();
        for named in [
            "in an issue its file, line, issue and fix",
            "`summary` is one string",
            "convention → style",
            "bug → correctness",
        ] {
            assert!(contract.contains(named), "{named}");
        }
    }

    /// The v0.1.46 gridcalc-sort diff review (Sonnet): the counts at the top, a lowercase
    /// decision, a summary object. Every violation is one the contract's mapping names.
    /// v0.1.46 tabby-currency: the diff review (Sonnet) replied in the example shape of
    /// `senior_developer/code-review.md` (pinned upstream, not editable here). Each member it
    /// got wrong is mapped by a rule the contract states, and the mapped reply passes.
    #[test]
    fn the_tabby_review_reply_breaks_only_rules_the_contract_maps() {
        let reply = serde_json::json!({
            "issues": [{"severity": "major", "category": "bug", "file": "src/money.js", "line": "41",
                "issue": "Rounds before converting.", "fix": "Convert, then round."}],
            "summary": {"decision": "REQUEST_CHANGES", "text": "One rounding bug."}
        });
        let report = validate_body(DocumentTypeKey::Review, &reply, &ReferenceSets::default());
        assert!(!report.violations.is_empty());
        let contract = diff_review_prompt();
        for rule in [
            "category bug → correctness",
            "issue → description",
            "fix → proposedAction",
            "file → location {\"kind\": \"file\", \"ref\": file}",
            "\"12\" → {\"start\": 12, \"end\": 12}",
            "REQUEST_CHANGES or request_changes → request_changes",
            "summary.text → summary, a string",
            "number the issues R1, R2, … as id",
        ] {
            assert!(contract.contains(rule), "{rule}");
        }
        let mapped = serde_json::json!({
            "subject": {"kind": "diff", "id": "wt-1", "revision": "a2e1b4b"},
            "verdict": "request_changes",
            "summary": "One rounding bug.",
            "issues": [{"id": "R1", "severity": "major", "category": "correctness",
                "description": "Rounds before converting.", "proposedAction": "Convert, then round.",
                "location": {"kind": "file", "ref": "src/money.js", "lines": {"start": 41, "end": 41}}}]
        });
        let report = validate_body(DocumentTypeKey::Review, &mapped, &ReferenceSets::default());
        assert!(report.violations.is_empty(), "{:?}", report.violations);
    }

    /// v0.1.46 tabby-currency: every ux-spec screen state was `{"design": "…"}` (8 ×
    /// SHAPE.INVALID_UNION). The contract rendered the state as "object or object", naming no
    /// member, and the repair was told only "no union option matched".
    #[test]
    fn a_union_names_the_members_of_each_form_in_the_contract_and_the_repair() {
        let contract = prompt_contract(DocumentTypeKey::UxSpec);
        assert!(!contract.contains("object or object"), "{contract}");
        assert!(
            contract.contains("{description: string(")
                && contract.contains("or {notApplicable: literal true, reason: string("),
            "{contract}"
        );
        let mut body = examples::prompt_example(DocumentTypeKey::UxSpec).clone();
        body["screens"][0]["states"]["empty"] = serde_json::json!({"design": "An empty list."});
        let report = validate_body(DocumentTypeKey::UxSpec, &body, &ReferenceSets::default());
        let union: Vec<&Violation> = report
            .violations
            .iter()
            .filter(|v| v.code == "SHAPE.INVALID_UNION")
            .collect();
        assert_eq!(union.len(), 1, "{:?}", report.violations);
        assert_eq!(union[0].pointer, "/screens/0/states/empty");
        assert_eq!(
            union[0].message,
            "matches none of the forms allowed here: {\"description\"} or {\"notApplicable\": true, \"reason\"}; it has design"
        );
        // A form's own members with a wrong value: the repair says what is wrong in it.
        body["screens"][0]["states"]["empty"] = serde_json::json!({"description": 5});
        let report = validate_body(DocumentTypeKey::UxSpec, &body, &ReferenceSets::default());
        let union: Vec<&str> = report
            .violations
            .iter()
            .filter(|v| v.code == "SHAPE.INVALID_UNION")
            .map(|v| v.message.as_str())
            .collect();
        assert_eq!(
            union,
            ["matches none of the forms allowed here: {\"description\"} or {\"notApplicable\": true, \"reason\"}; it has the members of {\"description\"}, but description is wrong (expected string (got number))"],
            "{:?}",
            report.violations
        );
        // What the value is, when it is no object with a form's members.
        for (value, got) in [
            (serde_json::json!({}), "; it has no members"),
            (serde_json::json!([]), "; it is an array"),
            (serde_json::json!("An empty list."), "; it is a string"),
            (serde_json::json!(true), "; it is a boolean"),
            (serde_json::json!(null), "; it is null"),
        ] {
            body["screens"][0]["states"]["empty"] = value;
            let report = validate_body(DocumentTypeKey::UxSpec, &body, &ReferenceSets::default());
            assert!(
                report
                    .violations
                    .iter()
                    .any(|v| v.code == "SHAPE.INVALID_UNION" && v.message.ends_with(got)),
                "{got}: {:?}",
                report.violations
            );
        }
        // A string form is named as one.
        let mut body = examples::prompt_example(DocumentTypeKey::UxSpec).clone();
        body["screens"][0]["components"] = serde_json::json!([5]);
        let report = validate_body(DocumentTypeKey::UxSpec, &body, &ReferenceSets::default());
        assert!(
            report
                .violations
                .iter()
                .any(|v| v.code == "SHAPE.INVALID_UNION"
                    && v.message.starts_with(
                        "matches none of the forms allowed here: a string or {\"name\""
                    )
                    && v.message.ends_with("; it is a number")),
            "{:?}",
            report.violations
        );
    }

    #[test]
    fn the_v0146_review_reply_breaks_only_rules_the_contract_states() {
        let reply = serde_json::json!({
            "issues": [],
            "summary": {"decision": "approve", "text": "I reviewed the whole diff."},
            "filesReviewed": 5,
            "issuesBySeverity": {"critical": 0, "major": 0, "minor": 0, "style": 0}
        });
        let report = validate_body(DocumentTypeKey::Review, &reply, &ReferenceSets::default());
        let codes: Vec<&str> = report.violations.iter().map(|v| v.code.as_str()).collect();
        assert!(codes.contains(&"SHAPE.UNRECOGNIZED_KEYS"), "{codes:?}");
        assert!(codes.contains(&"SHAPE.INVALID_TYPE"), "{codes:?}");
        let contract = diff_review_prompt();
        for named in [
            "filesReviewed and issuesBySeverity are dropped wherever they are (in summary or at the top)",
            "APPROVE or approve → verdict approve",
            "summary.text → summary",
        ] {
            assert!(contract.contains(named), "{named}");
        }
        let mapped = serde_json::json!({
            "subject": {"kind": "diff", "id": "wt-1", "revision": "a2e1b4b"},
            "verdict": "approve",
            "summary": reply["summary"]["text"],
            "issues": []
        });
        let report = validate_body(DocumentTypeKey::Review, &mapped, &ReferenceSets::default());
        assert!(report.violations.is_empty(), "{:?}", report.violations);
    }

    /// The diff reviewer's own guidance (`code-review.md`) asks for `summary.decision` and
    /// `issues[].file`; the gridcalc-sort review used that shape and was sent back for it. Read
    /// through the mapping a diff review's prompt states (`ports::guidance_mapping`), that reply
    /// is a valid review.
    #[test]
    fn a_code_review_reply_mapped_as_the_contract_says_is_a_valid_review() {
        let reply = serde_json::json!({
            "issues": [{"file": "src/ops.js", "line": "12", "severity": "major", "category": "test-coverage",
                "issue": "No test covers an empty selection.", "fix": "Add one."}],
            "summary": {"decision": "REQUEST_CHANGES", "text": "Checked the sort.", "filesReviewed": 2,
                "issuesBySeverity": {"critical": 0, "major": 1, "minor": 0, "style": 0}}
        });
        let mapped = serde_json::json!({
            "subject": {"kind": "diff", "id": "wt-1", "revision": "abc"},
            "verdict": "request_changes",
            "summary": reply["summary"]["text"],
            "issues": [{"id": "R1", "severity": "major", "category": "test",
                "description": reply["issues"][0]["issue"], "proposedAction": reply["issues"][0]["fix"],
                "location": {"kind": "file", "ref": "src/ops.js", "lines": {"start": 12, "end": 12}}}]
        });
        let report = validate_body(DocumentTypeKey::Review, &mapped, &ReferenceSets::default());
        assert!(report.violations.is_empty(), "{:?}", report.violations);
        let raw = validate_body(DocumentTypeKey::Review, &reply, &ReferenceSets::default());
        assert!(
            !raw.violations.is_empty(),
            "the guidance's own shape is not a review"
        );
    }

    /// `shape::form` names a union option by its kind. Only the kinds a schema's union holds can
    /// reach it; an arm for a kind no union holds is unreachable code (delete it or test it).
    #[test]
    fn form_has_no_arm_for_a_kind_no_union_holds() {
        use std::collections::BTreeSet;
        fn kind(s: &shape::Shape) -> &'static str {
            match s {
                shape::Shape::Str { .. } => "str",
                shape::Shape::Num { .. } => "num",
                shape::Shape::Bool => "bool",
                shape::Shape::Enum(_) => "enum",
                shape::Shape::Lit(_) => "lit",
                shape::Shape::Arr { .. } => "arr",
                shape::Shape::Obj(_) => "obj",
                shape::Shape::Union(_) => "union",
            }
        }
        fn walk(s: &shape::Shape, held: &mut BTreeSet<&'static str>) {
            match s {
                shape::Shape::Union(options) => {
                    for o in options {
                        held.insert(kind(o));
                        walk(o, held);
                    }
                }
                shape::Shape::Obj(fields) => fields.iter().for_each(|f| walk(&f.shape, held)),
                shape::Shape::Arr { item, .. } => walk(item, held),
                _ => {}
            }
        }
        let mut held = BTreeSet::new();
        for k in DocumentTypeKey::ALL {
            walk(schemas::body_shape(*k), &mut held);
        }
        // The kinds `shape::form` names: an object by its members, anything else as a string.
        let arms: BTreeSet<&str> = ["str", "obj"].into_iter().collect();
        let unreachable: Vec<&&str> = arms.iter().filter(|a| !held.contains(**a)).collect();
        assert!(
            unreachable.is_empty(),
            "arms no union can reach: {unreachable:?}"
        );
        // And a union of another kind would be named "a string": give `form` an arm first.
        let unnamed: Vec<&&str> = held.iter().filter(|h| !arms.contains(**h)).collect();
        assert!(
            unnamed.is_empty(),
            "union kinds form has no arm for: {unnamed:?}"
        );
    }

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

    /// The plan's prompt example shows one guard, marked as the rule says.
    #[test]
    fn the_plan_prompt_example_marks_one_guard() {
        let plan = examples::prompt_example(DocumentTypeKey::Plan);
        let marked: Vec<&serde_json::Value> = plan["acceptanceTests"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["constraint"] == serde_json::Value::Bool(true))
            .collect();
        assert_eq!(marked.len(), 1, "{plan}");
        let contract = prompt_contract(DocumentTypeKey::Plan);
        assert!(contract.contains("\"constraint\":true"), "{contract}");
    }

    #[test]
    fn the_plan_contract_says_how_a_guard_is_marked() {
        let plan = prompt_contract(DocumentTypeKey::Plan);
        assert!(plan.contains(PLAN_CONSTRAINT_RULE), "{plan}");
        assert!(plan.contains("    constraint?: literal "), "{plan}");
        let work_brief = prompt_contract(DocumentTypeKey::WorkBrief);
        assert!(work_brief.contains(PLAN_CONSTRAINT_RULE), "{work_brief}");
        for k in DocumentTypeKey::ALL
            .iter()
            .filter(|k| !matches!(**k, DocumentTypeKey::Plan | DocumentTypeKey::WorkBrief))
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

    /// Up-front producer contracts for research (findings), plan, and test-spec state every
    /// validator key, type, size/length limit, and asked-string rule, and repair prompts quote
    /// exact violation codes, paths, limits, allowed keys, and expected vs received types while
    /// keeping validators strictly enforced.
    #[test]
    fn first_draft_contracts_and_repair_prompts_state_exact_limits_keys_types_and_asked_rules() {
        use DocumentTypeKey as K;

        let findings_contract = prompt_contract(K::Findings);
        for expected in [
            "SHAPE.UNRECOGNIZED_KEYS",
            "findings[]: {id, rank, title, detail, score, evidenceIds}",
            "SHAPE.INVALID_TYPE",
            "SHAPE.TOO_BIG",
            "summary: max 8000 chars",
            "findings[].title: max 200 chars",
            "findings[].detail: max 8000 chars",
        ] {
            assert!(
                findings_contract.contains(expected),
                "findings contract missing {expected:?}:\n{findings_contract}"
            );
        }

        let plan_contract = prompt_contract(K::Plan);
        for expected in [
            "SHAPE.UNRECOGNIZED_KEYS",
            "tasks[]: {id, title, files, testIntent, dependsOn}",
            "tasks[].testIntent: max 2000 chars",
            "tasks[].title: max 200 chars",
            "summary: max 8000 chars",
            "48 KiB",
            "ASKED.ITEM_MISSING",
            "ASKED.ITEM_CONTRADICTED",
        ] {
            assert!(
                plan_contract.contains(expected),
                "plan contract missing {expected:?}:\n{plan_contract}"
            );
        }

        let spec_contract = prompt_contract(K::TestSpec);
        for expected in [
            "SHAPE.UNRECOGNIZED_KEYS",
            "cases[]: {id, taskId, behavior, given?, when?, expected}",
            "SHAPE.INVALID_TYPE",
            "cases[].expected: max 2000 chars",
            "48 KiB",
            "ASKED.ITEM_CONTRADICTED",
            "ASKED.EXACT_STRING_CHANGED",
        ] {
            assert!(
                spec_contract.contains(expected),
                "test-spec contract missing {expected:?}:\n{spec_contract}"
            );
        }

        // Strict validators remain enforced and report exact allowed keys, sizes, and types.
        let mut bad_findings = examples::valid_example(K::Findings);
        bad_findings["findings"][0]["score_note"] = serde_json::json!("extra");
        let rep = validate_body(K::Findings, &bad_findings, &ReferenceSets::default());
        assert!(!rep.ok);
        let uk = rep
            .violations
            .iter()
            .find(|v| v.code == "SHAPE.UNRECOGNIZED_KEYS")
            .expect("extra key rejected");
        assert_eq!(uk.pointer, "/findings/0");
        assert!(uk.message.contains("score_note"), "{uk:?}");
        assert!(
            uk.message
                .contains("allowed keys: id, rank, title, detail, score, evidenceIds"),
            "{uk:?}"
        );

        let mut bad_plan = examples::valid_example(K::Plan);
        bad_plan["tasks"][0]["testIntent"] = serde_json::json!("x".repeat(2118));
        let rep = validate_body(K::Plan, &bad_plan, &ReferenceSets::default());
        assert!(!rep.ok);
        let big = rep
            .violations
            .iter()
            .find(|v| v.code == "SHAPE.TOO_BIG")
            .expect("oversized testIntent rejected");
        assert_eq!(big.pointer, "/tasks/0/testIntent");
        assert!(
            big.message.contains("2000") && big.message.contains("2118"),
            "{big:?}"
        );

        let mut bad_spec = examples::valid_example(K::TestSpec);
        bad_spec["cases"][0]
            .as_object_mut()
            .unwrap()
            .remove("expected");
        bad_spec["cases"][0]["behavior"] = serde_json::json!(["not", "a", "string"]);
        let rep = validate_body(K::TestSpec, &bad_spec, &ReferenceSets::default());
        assert!(!rep.ok);
        let missing = rep
            .violations
            .iter()
            .find(|v| v.code == "SHAPE.INVALID_TYPE" && v.pointer == "/cases/0/expected")
            .expect("missing required field rejected");
        assert!(
            missing.message.contains("missing required field")
                && missing.message.contains("string (len 1..=2000 characters)"),
            "{missing:?}"
        );
        let wrong_type = rep
            .violations
            .iter()
            .find(|v| v.code == "SHAPE.INVALID_TYPE" && v.pointer == "/cases/0/behavior")
            .expect("wrong type rejected");
        assert!(
            wrong_type.message.contains("expected string (got array)"),
            "{wrong_type:?}"
        );

        // Repair prompt quotes violation codes, pointers, messages, and exact schema hints.
        let repair_req: crate::ports::AgentRequest = serde_json::from_value(serde_json::json!({
            "op_id": "op-repair", "workflow_id": "wf", "project_id": "p", "issue_id": "i",
            "role": "tester", "action": "write-tests", "document_type": "test-spec",
            "brief": "Write test spec", "inputs": [], "previous": bad_spec,
            "violations": rep.violations, "attempt": 1, "round": 0
        }))
        .unwrap();
        let repair_prompt = repair_req.render_prompt();
        assert!(
            repair_prompt.contains("Violation SHAPE.INVALID_TYPE at /cases/0/expected"),
            "{repair_prompt}"
        );
        assert!(
            repair_prompt.contains("expected string (got array)"),
            "{repair_prompt}"
        );
        assert!(
            repair_prompt.contains("Schema rule: expected string (len 1..=2000 characters)"),
            "{repair_prompt}"
        );

        // Non-object union arms (e.g. UxSpec screens[].components[] string alternative) also
        // surface their length bounds in the up-front contract.
        let ux_contract = prompt_contract(K::UxSpec);
        assert!(
            ux_contract.contains("screens[].components[]: max 2000 chars (min 1)"),
            "ux-spec contract must include non-object union arm limits:\n{ux_contract}"
        );
    }
}
