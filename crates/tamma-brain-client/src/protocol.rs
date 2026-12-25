//! Exact v1 wire DTOs of the Tamma AI workflow Brain (`tamma-brain-protocol::v1`).
//!
//! The Brain hands the client **one compiled step directive at a time**: no DTO here carries a
//! workflow graph, a template, a branching rule or a threshold. Receipts are compact (status,
//! document digests, pass/fail flags); customer source code is never sent. `run_token` is an
//! encrypted, authenticated blob the client echoes back verbatim.
//!
//! These types are a field-for-field mirror of the server crate (without its JSON-schema
//! derives) so the Desktop never links server code. `StartRunRequest` and the other
//! request types that the server marks `deny_unknown_fields` keep that attribute here too.

use serde::{Deserialize, Serialize};
pub use tamma_core::roles::CanonicalRole;

/// Protocol version string echoed in every response.
pub const PROTOCOL_VERSION: &str = "v1";
/// Protocol v2 adds the non-terminal `await_human` decision, the delivery stages (`push`,
/// `open_pull_request`, `merge`), `halt(wait_expired)`, the `not_delivered` run outcome and
/// `POST /v1/workflows/respond`. The Desktop asks for it on every run it starts, through
/// [`PROTOCOL_VERSION_HEADER`] (never the start body: a v1-only server rejects unknown body
/// fields but ignores the header, and runs the v1 cycle).
pub const PROTOCOL_VERSION_V2: &str = "v2";
/// Request header negotiating the protocol version on `POST /v1/workflows/start`.
pub const PROTOCOL_VERSION_HEADER: &str = "x-tamma-protocol-version";
/// Request header advertising comma-separated client capabilities (such as `optional_max_turns`)
/// on every `POST /v1/workflows/start` and `POST /v1/lite/workflows/start`. Carried as a header
/// (like [`PROTOCOL_VERSION_HEADER`]) so plain v1 start bodies stay compatible with strict v1-only
/// servers that reject unknown body fields.
pub const CLIENT_CAPABILITIES_HEADER: &str = "x-tamma-client-capabilities";

/// Header carrying the device-bound DPoP proof.
pub const DPOP_HEADER: &str = "x-tamma-dpop";
/// Header carrying a DPoP proof from an already-registered device that authorizes
/// registering an additional device for the same seat.
pub const DPOP_AUTHORIZER_HEADER: &str = "x-tamma-dpop-authorizer";
/// The raw Ed25519 device public key (base64url) beside a key proof to the identity portal,
/// which keeps only the key's thumbprint.
pub const DEVICE_KEY_HEADER: &str = "x-tamma-device-key";
/// Header set on responses served from the idempotency cache.
pub const IDEMPOTENT_REPLAY_HEADER: &str = "x-tamma-idempotent-replay";

/// Route paths (`tamma-brain-server::routes`).
pub mod paths {
    pub const REGISTER_DEVICE: &str = "/v1/devices/register";
    pub const REVOKE_DEVICE: &str = "/v1/devices/revoke";
    pub const START: &str = "/v1/workflows/start";
    /// A paid seat's explicit choice of Tamma AI Lite (any tier; never falls back).
    pub const LITE_START: &str = "/v1/lite/workflows/start";
    /// Registers this device on Lite's own registry (before the first explicit-Lite start).
    pub const LITE_REGISTER_DEVICE: &str = "/v1/lite/devices/register";
    /// Full Brain playbook catalog (returns 404 until deployed on the Full gateway).
    pub const CATALOG: &str = "/v1/workflows/catalog";
    /// Lite playbook catalog (any signed-in seat registered for Lite).
    pub const LITE_CATALOG: &str = "/v1/lite/workflows/catalog";
    pub const NEXT_STEP: &str = "/v1/workflows/next-step";
    pub const EVALUATE: &str = "/v1/workflows/evaluate";
    pub const RESPOND: &str = "/v1/workflows/respond";
    pub const EVENTS: &str = "/v1/workflows/events";
    /// The seat's unfinished root runs (to resume after a restart). Full Brain only.
    pub const ACTIVE: &str = "/v1/workflows/active";
    /// Ends a root run the seat owns (`halt: cancelled`). Full Brain only.
    pub const CANCEL: &str = "/v1/workflows/cancel";
    pub const HEALTHZ: &str = "/healthz";
}

/// Input bounds enforced server-side (used for client-side pre-validation).
pub mod limits {
    pub const MAX_TITLE_CHARS: usize = 256;
    pub const MAX_SUMMARY_CHARS: usize = 4_000;
    pub const MAX_LABELS: usize = 16;
    pub const MAX_LABEL_CHARS: usize = 64;
    pub const MAX_DOCUMENTS: usize = 16;
    pub const MAX_DOCUMENT_SUMMARY_CHARS: usize = 2_000;
    pub const MAX_NOTES_CHARS: usize = 2_000;
    pub const MAX_ID_CHARS: usize = 128;
    pub const MAX_BODY_BYTES: usize = 256 * 1024;
    pub const MAX_CHILD_SUMMARIES: usize = 8;
    pub const MAX_EXACT_CALLS: usize = 16;
    pub const MAX_WAIT_OPTIONS: usize = 8;
    pub const MAX_WAIT_OPTION_LABEL_CHARS: usize = 128;
    pub const MAX_QUESTION_CHARS: usize = 1_000;
    pub const MAX_ANSWER_CHARS: usize = 4_000;
    pub const MAX_RUN_EVENTS: usize = 256;
    /// Questions one `desktop-requirements` receipt or wait may carry.
    pub const MAX_WAIT_QUESTIONS: usize = 8;
    pub const MAX_WAIT_QUESTION_OPTIONS: usize = 8;
    pub const MAX_WAIT_QUESTION_OPTION_CHARS: usize = 256;
    /// Runs `/v1/workflows/active` lists at most.
    pub const MAX_ACTIVE_RUNS: usize = 50;
    /// Each `run_context` field (characters).
    pub const MAX_RUN_CONTEXT_FIELD_CHARS: usize = 256;
    /// Root runs have depth 0; a child may be spawned only while
    /// `child_depth <= MAX_WORKFLOW_DEPTH`. One bound for every crate: `tamma_core`'s.
    pub use tamma_core::MAX_WORKFLOW_DEPTH;
    /// Earlier stage ids one step directive may declare in `reads_stages`.
    pub const MAX_READS_STAGES: usize = 8;
}

/// Commercial seat tier, carried in the verified seat token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatTier {
    /// Free seats run Basic Local Orc on Desktop and never use the Brain.
    #[default]
    Free,
    Pro,
    Team,
    Enterprise,
}

impl SeatTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            SeatTier::Free => "free",
            SeatTier::Pro => "pro",
            SeatTier::Team => "team",
            SeatTier::Enterprise => "enterprise",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "free" => Some(SeatTier::Free),
            "pro" => Some(SeatTier::Pro),
            "team" => Some(SeatTier::Team),
            "enterprise" => Some(SeatTier::Enterprise),
            _ => None,
        }
    }
}

/// Product surface of a seat, selecting a disjoint Elsa cell pool.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum CellPool {
    #[default]
    Desktop,
    Saas,
}

/// Agent role a step must be executed as (D15-1).
///
/// The 15 canonical roles ([`tamma_core::roles::CanonicalRole`]) plus the three v1/v2 names a
/// run started before v3 still sends: `planner`, `implementer` and `repairer`. Those keep
/// their own name on the wire and their step semantics here (a repairer's step reads the last
/// check output, a planner's step saves the plan), and route as their canonical role
/// ([`Role::canonical`]): `architect`, `developer`, `developer`. Any other name, `triager`
/// included, fails to deserialize, so a directive carrying it is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Orchestrator,
    ProductOwner,
    Developer,
    Devops,
    Sre,
    Tester,
    Architect,
    Reviewer,
    Pentester,
    TechWriter,
    UxDesigner,
    Researcher,
    Dba,
    ScrumMaster,
    Support,
    /// v1/v2: routes as [`Role::Architect`].
    Planner,
    /// v1/v2: routes as [`Role::Developer`].
    Implementer,
    /// v1/v2: routes as [`Role::Developer`].
    Repairer,
}

impl Role {
    /// The 15 canonical roles, in [`tamma_core::roles::CanonicalRole::ALL`]'s order.
    pub const ALL_CANONICAL: [Role; 15] = [
        Role::Orchestrator,
        Role::ProductOwner,
        Role::Developer,
        Role::Devops,
        Role::Sre,
        Role::Tester,
        Role::Architect,
        Role::Reviewer,
        Role::Pentester,
        Role::TechWriter,
        Role::UxDesigner,
        Role::Researcher,
        Role::Dba,
        Role::ScrumMaster,
        Role::Support,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Role::Planner => "planner",
            Role::Implementer => "implementer",
            Role::Repairer => "repairer",
            other => other.canonical().as_str(),
        }
    }

    /// The canonical role this step's turn routes and records as.
    pub const fn canonical(self) -> CanonicalRole {
        match self {
            Role::Orchestrator => CanonicalRole::Orchestrator,
            Role::ProductOwner => CanonicalRole::ProductOwner,
            Role::Developer | Role::Implementer | Role::Repairer => CanonicalRole::Developer,
            Role::Devops => CanonicalRole::Devops,
            Role::Sre => CanonicalRole::Sre,
            Role::Tester => CanonicalRole::Tester,
            Role::Architect | Role::Planner => CanonicalRole::Architect,
            Role::Reviewer => CanonicalRole::Reviewer,
            Role::Pentester => CanonicalRole::Pentester,
            Role::TechWriter => CanonicalRole::TechWriter,
            Role::UxDesigner => CanonicalRole::UxDesigner,
            Role::Researcher => CanonicalRole::Researcher,
            Role::Dba => CanonicalRole::Dba,
            Role::ScrumMaster => CanonicalRole::ScrumMaster,
            Role::Support => CanonicalRole::Support,
        }
    }

    /// A v1/v2 name (`planner`, `implementer`, `repairer`).
    pub const fn is_legacy(self) -> bool {
        matches!(self, Role::Planner | Role::Implementer | Role::Repairer)
    }
}

impl From<CanonicalRole> for Role {
    fn from(role: CanonicalRole) -> Self {
        match role {
            CanonicalRole::Orchestrator => Role::Orchestrator,
            CanonicalRole::ProductOwner => Role::ProductOwner,
            CanonicalRole::Developer => Role::Developer,
            CanonicalRole::Devops => Role::Devops,
            CanonicalRole::Sre => Role::Sre,
            CanonicalRole::Tester => Role::Tester,
            CanonicalRole::Architect => Role::Architect,
            CanonicalRole::Reviewer => Role::Reviewer,
            CanonicalRole::Pentester => Role::Pentester,
            CanonicalRole::TechWriter => Role::TechWriter,
            CanonicalRole::UxDesigner => Role::UxDesigner,
            CanonicalRole::Researcher => Role::Researcher,
            CanonicalRole::Dba => Role::Dba,
            CanonicalRole::ScrumMaster => Role::ScrumMaster,
            CanonicalRole::Support => Role::Support,
        }
    }
}

/// Capability/cost tier hint from v1/v2 directives.
///
/// Deprecated and ignored for model selection on v3 directives when `role` is present
/// (D15-5 / Owner Rule 3): every AI turn resolves its model strictly via its canonical
/// `role` in D13 `ModelRoutingConfig`. Kept for v1/v2 wire compatibility.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ModelTier {
    Fast,
    #[default]
    Balanced,
    Frontier,
}

/// Closed intent classification for flow-only routing (D15-5, CT-5).
///
/// Zero free-text fields; signals influence **flow selection only**, never model selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskIntentClass {
    /// Status-shaped questions ("is X done?", "what's waiting on me?", "did we decide Y?",
    /// "why did the run stop?"). Routes unconditionally to `status-answer` (D15-26).
    StatusQuestion,
    /// Implementing, fixing, refactoring, or modifying code or artifacts.
    Change,
    /// Investigating, debugging, triaging, or diagnosing a defect or incident.
    Investigate,
    /// Planning, specifying, or designing architecture/requirements.
    Design,
    /// Reviewing, auditing, testing, or verifying work.
    Verify,
    /// Operating, releasing, deploying, or maintaining infrastructure/repo hygiene.
    Operate,
    #[default]
    Unknown,
}

/// Closed issue kind classification for flow-only routing (D15-5, CT-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskIssueKind {
    Feature,
    Bug,
    Incident,
    Security,
    Refactor,
    Docs,
    Chore,
    Question,
    #[default]
    Unknown,
}

/// Closed repository size bucket for flow-only routing (D15-5, CT-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoSizeBucket {
    Tiny,
    Small,
    Medium,
    Large,
    Monorepo,
    #[default]
    Unknown,
}

impl RepoSizeBucket {
    /// Classifies a tracked file count into a closed bucket without sending exact counts or paths.
    pub const fn from_file_count(files: usize) -> Self {
        match files {
            0..=50 => Self::Tiny,
            51..=300 => Self::Small,
            301..=2_000 => Self::Medium,
            2_001..=10_000 => Self::Large,
            _ => Self::Monorepo,
        }
    }
}

/// Closed, zero-free-text routing signals sent in [`ClientStartFacts`] to Brain's
/// `BrainCellWorkflowRouter` (Full, feeding D14-2) and Local/Lite flow routers (D15-5, CT-5).
///
/// Signals influence **flow selection only** — never model selection (Owner Rule 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSignals {
    #[serde(default)]
    pub intent_class: TaskIntentClass,
    #[serde(default)]
    pub issue_kind: TaskIssueKind,
    #[serde(default)]
    pub cause_unknown: bool,
    #[serde(default)]
    pub repo_size_bucket: RepoSizeBucket,
    #[serde(default)]
    pub touches_ui: bool,
    #[serde(default)]
    pub touches_infra: bool,
    #[serde(default)]
    pub touches_auth_or_data: bool,
    #[serde(default)]
    pub cross_service: bool,
}

impl TaskSignals {
    /// Deterministic flow-only selection for Local/Lite routing (D15-5, D15-26, CT-5).
    ///
    /// - Any status-shaped question (`intent_class == StatusQuestion`) routes unconditionally
    ///   to `"status-answer"`, never a direct answer.
    /// - Unknown-cause bugs route to `"desktop-debug"`.
    /// - High-risk / cross-cutting / large-repo / design tasks route to `"desktop-issue-cycle"`.
    /// - Bounded changes route to `"desktop-coding"`.
    ///
    /// Never influences model selection: every AI turn uses its canonical role's D13 model order.
    pub const fn recommended_flow(&self) -> &'static str {
        if matches!(self.intent_class, TaskIntentClass::StatusQuestion) {
            return "status-answer";
        }
        if matches!(
            self.issue_kind,
            TaskIssueKind::Bug | TaskIssueKind::Incident
        ) && self.cause_unknown
        {
            return "desktop-debug";
        }
        if self.touches_auth_or_data
            || self.cross_service
            || self.touches_infra
            || matches!(
                self.repo_size_bucket,
                RepoSizeBucket::Large | RepoSizeBucket::Monorepo
            )
            || matches!(
                self.intent_class,
                TaskIntentClass::Design | TaskIntentClass::Investigate
            )
        {
            return "desktop-issue-cycle";
        }
        "desktop-coding"
    }
}

/// Closed client-side facts sent on v3 `POST /v1/workflows/start` requests (D14-1 / D15-5).
///
/// Optional and omitted when absent so strict v1/v2 servers keep working untouched.
/// Rejects any unknown fields (`deny_unknown_fields`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientStartFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_signals: Option<TaskSignals>,
}

/// Compact, client-supplied description of the work item.
///
/// On the wire the title, summary and labels go through [`crate::scrub`]: pasted credentials and
/// home folders (the computer's user name) never leave, whoever built the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueContext {
    #[serde(serialize_with = "scrub_title")]
    pub title: String,
    #[serde(default, serialize_with = "scrub_summary")]
    pub summary: String,
    #[serde(default, serialize_with = "scrub_labels")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing)]
    pub language: Option<String>,
}

fn scrub_title<S: serde::Serializer>(v: &str, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&crate::scrub::scrub_clipped(v, limits::MAX_TITLE_CHARS))
}

fn scrub_summary<S: serde::Serializer>(v: &str, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&crate::scrub::scrub_clipped(v, limits::MAX_SUMMARY_CHARS))
}

fn scrub_labels<S: serde::Serializer>(v: &[String], s: S) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeSeq;
    let mut seq = s.serialize_seq(Some(v.len()))?;
    for label in v {
        seq.serialize_element(&crate::scrub::scrub_clipped(label, limits::MAX_LABEL_CHARS))?;
    }
    seq.end()
}

// ---------------------------------------------------------------------------------------------
// Devices
// ---------------------------------------------------------------------------------------------

/// Register an Ed25519 device key for the authenticated seat (proof of possession via DPoP).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterDeviceRequest {
    pub device_id: String,
    /// Raw 32-byte Ed25519 public key, base64url without padding.
    pub public_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterDeviceResponse {
    pub device_id: String,
    pub key_thumbprint: String,
    pub registered_at_ms: u64,
}

/// Revoke a lost or compromised device of the caller's seat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeDeviceRequest {
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeDeviceResponse {
    pub revoked: bool,
}

// ---------------------------------------------------------------------------------------------
// Runs & steps
// ---------------------------------------------------------------------------------------------

/// Start a run of a **server-side** playbook. Only `workflow_id` selects the workflow;
/// user-authored workflow definitions are not accepted (unknown fields are rejected).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartRunRequest {
    pub workflow_id: String,
    pub issue: IssueContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_request_id: Option<String>,
    /// `"v2"` for workflows that need it (`desktop-requirements`, `desktop-issue-cycle`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    /// Where the run comes from on this computer: opaque ids only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_context: Option<RunContext>,
    /// What this client can do beyond its protocol version (Tamma #732, #745). A v2 start
    /// declares [`CAPABILITY_FILE_ISSUE`]; the cell ignores values it does not know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    /// This run fixes an issue another run filed with `when: fix_next` (Tamma #745). Sent with
    /// that run's `follow_up.run_id` as `client_request_id`, so a second start replays the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_of: Option<FollowUpOf>,
    /// Closed v3 client start facts (including [`TaskSignals`] for flow-only routing, D15-5).
    /// Omitted on v1/v2 starts for strict backward compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_facts: Option<ClientStartFacts>,
    /// Engine 8: closed scalar inputs required by the flow (`{name: value}`, never free text).
    /// Omitted when empty for backward compatibility.
    #[serde(
        default,
        skip_serializing_if = "omit_report_map",
        serialize_with = "serialize_valid_report_map"
    )]
    pub inputs: std::collections::BTreeMap<String, ReportValue>,
}

/// The client runs the `file_issue` step: it files (or reuses, by exact title) a tracker issue
/// for review findings deferred as a known issue or tech debt (Tamma #745).
pub const CAPABILITY_FILE_ISSUE: &str = "file_issue";
/// The client accepts `ExactCall::ProviderTurn` when `max_turns` is omitted or `null` (meaning no
/// turn limit). Older clients that do not declare this capability keep receiving a legacy integer
/// `max_turns` from the gateway so strict older decoders do not break.
pub const CAPABILITY_OPTIONAL_MAX_TURNS: &str = "optional_max_turns";
/// The client honours `StepDirective.reads_stages` by assembling those earlier stages' latest
/// completed local outputs on the device (stopping mutating steps on missing or truncated output
/// and noting them on read-only steps). Older clients without this capability receive HTTP 426
/// for workflows that declare `reads_stages`.
pub const CAPABILITY_READS_STAGES: &str = "reads_stages";
/// Engine 7: the client runs `StepDirective.for_each` steps once per target from the referenced
/// local stage output and reports every target in `StepReceipt.items` (including `"items": []`
/// for an empty list). Declared in the start request's JSON `capabilities` array so the cell
/// admits `for_each` flows instead of refusing with `422 client_update_required`.
pub const CAPABILITY_FOR_EACH: &str = "for_each";
/// Engine 9: the client fills `brief_fill`, `question_fill`, `questions_from`, and
/// `tracker_action.params` locally on device, keeps `answer_stays_local` text on device, sends
/// `answer_not_shown` when a wait cannot be filled, and reports `after_calls` in
/// `StepReceipt.calls`.
pub const CAPABILITY_CALLS_AND_FILL: &str = "calls_and_fill";
/// Engine 10: the client runs multi-seat review steps (`StepDirective.seats` + `pass`) with
/// strict cross-provider author exclusion (unfillable seats count as `undecided`), reports
/// `StepReceipt.votes` + `result`, and offers `RunSummary.next_flow` to the person without
/// auto-starting it.
pub const CAPABILITY_SEATS: &str = "seats";
/// Engine 13: the client validates and assembles Brain-supplied `StepDirective.prompt.parts`
/// (`role`, `action`, `step`) in wire order, applies project → user → Brain precedence and
/// `render_template` to `role`/`action` parts, applies `brief_fill` only to `step` parts, and
/// reports `prompt.template_invalid` on template failure. Declared to both Full and Lite.
pub const CAPABILITY_STAGE_PROMPTS: &str = "stage_prompts";
/// Failure reason code reported when a stage prompt template is invalid or cannot be rendered.
pub const PROMPT_TEMPLATE_INVALID: &str = "prompt.template_invalid";
/// Maximum parts allowed in `StagePrompt.parts` (Engine 13 contract).
pub const MAX_STAGE_PROMPT_PARTS: usize = 8;
/// Maximum UTF-8 byte length of a single `StagePromptPart` text (64 KiB).
pub const MAX_STAGE_PROMPT_PART_BYTES: usize = 65_536;
/// Maximum combined UTF-8 byte length of all `StagePrompt.parts` texts (128 KiB).
pub const MAX_STAGE_PROMPT_TOTAL_BYTES: usize = 131_072;
/// Comma-separated client capabilities advertised in [`CLIENT_CAPABILITIES_HEADER`] on every
/// start and catalog request.
pub const HEADER_CLIENT_CAPABILITIES: &str =
    "optional_max_turns,reads_stages,for_each,calls_and_fill,seats,stage_prompts";

/// The capabilities a v2 start body declares: `file_issue`, `optional_max_turns`,
/// `reads_stages`, `for_each`, `calls_and_fill`, `seats`, and `stage_prompts` on v2 runs only
/// (a v1 start body never sends the v2 `capabilities` field so strict v1-only servers still
/// accept it; every start also advertises [`HEADER_CLIENT_CAPABILITIES`] via
/// [`CLIENT_CAPABILITIES_HEADER`]).
pub fn capabilities_for(protocol_version: Option<&str>) -> Option<Vec<String>> {
    (protocol_version == Some(PROTOCOL_VERSION_V2)).then(|| {
        vec![
            CAPABILITY_FILE_ISSUE.to_owned(),
            CAPABILITY_OPTIONAL_MAX_TURNS.to_owned(),
            CAPABILITY_READS_STAGES.to_owned(),
            CAPABILITY_FOR_EACH.to_owned(),
            CAPABILITY_CALLS_AND_FILL.to_owned(),
            CAPABILITY_SEATS.to_owned(),
            CAPABILITY_STAGE_PROMPTS.to_owned(),
        ]
    })
}

/// A start's link to the run whose deferred issue it fixes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpOf {
    pub run_id: String,
    pub issue_number: u64,
}

/// What started a run on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOrigin {
    Chat,
    Issue,
    Connector,
}

/// Client-side ids of a run (opaque: salted hashes, never paths or names).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunContext {
    pub device_id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub origin: RunOrigin,
}

impl RunContext {
    /// Every field is non-empty and within [`limits::MAX_RUN_CONTEXT_FIELD_CHARS`].
    pub fn is_bounded(&self) -> bool {
        let ok = |v: &str| {
            !v.is_empty()
                && v.chars().count() <= limits::MAX_RUN_CONTEXT_FIELD_CHARS
                && !v.chars().any(char::is_control)
        };
        ok(&self.device_id)
            && ok(&self.thread_id)
            && self.project_id.as_deref().is_none_or(ok)
            && self.request_id.as_deref().is_none_or(ok)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartRunResponse {
    pub protocol_version: String,
    pub run_id: String,
    pub pack_version: String,
    pub workflow_version: String,
    pub run_token: String,
    pub directive: StepDirective,
    /// Whether the pinned workflow version delivers repository changes (`false` for read-only /
    /// report playbooks). Omitted by older gateways, where clients fail safe to `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivers_changes: Option<bool>,
}

/// Engine tier of a catalog playbook entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowCatalogTier {
    Lite,
    Full,
}

impl WorkflowCatalogTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            WorkflowCatalogTier::Lite => "lite",
            WorkflowCatalogTier::Full => "full",
        }
    }
}

/// One server-side playbook advertised by `GET /v1/lite/workflows/catalog` or
/// `GET /v1/workflows/catalog`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowCatalogEntry {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_version: Option<String>,
    pub tier: WorkflowCatalogTier,
    pub delivers_changes: bool,
    #[serde(default)]
    pub roles: Vec<Role>,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

/// Response from `GET /v1/lite/workflows/catalog` (or `GET /v1/workflows/catalog`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowCatalogResponse {
    pub protocol_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_version: Option<String>,
    #[serde(default)]
    pub workflows: Vec<WorkflowCatalogEntry>,
}

/// High-level execution kind declared on a Brain step directive (gateway pass-through).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    ProviderTurn,
    VerifyGate,
    GitAction,
    McpTool,
    ProjectProbe,
    HygieneAction,
    DoneFacts,
    TrackerAction,
    ComposeInstructions,
}

/// Importance level for optional Brain step narration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NarrationImportance {
    Normal,
    Important,
    Critical,
}

/// Optional human-readable narration metadata carried on a Brain step directive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepNarration {
    pub label: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    pub importance: NarrationImportance,
}

/// Optional retry policy metadata carried on a Brain step directive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepRetryPolicy {
    pub max_retries: u32,
    pub backoff_base_ms: u64,
    pub backoff_max_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turn_resumes: Option<u32>,
}

/// Approval policy mode on a Brain step directive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    Auto,
    AlwaysAsk,
}

/// Optional approval policy metadata carried on a Brain step directive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepApprovalPolicy {
    pub mode: ApprovalMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_level: Option<u8>,
}

/// Provenance of a check requested by [`ExactCall::VerifyGate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyCheckSource {
    Confirmed,
    ManifestDiscovered,
    Declared,
}

/// Detailed check specification carried on [`ExactCall::VerifyGate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyCheckSpec {
    pub check_id: String,
    pub source: VerifyCheckSource,
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// Closed set of repo-hygiene actions carried by [`ExactCall::HygieneAction`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HygieneActionKind {
    Scan,
    Propose,
    Apply,
}

/// Execution mode for `for_each` repetition (Engine 7 steps always use `sequential`; Engine 11
/// child flows may use `sequential` or `parallel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForEachMode {
    Sequential,
    Parallel,
}

/// Failure handling policy for `for_each` repetition (Engine 7 steps always use `stop`; Engine 11
/// child flows may use `stop` or `continue`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForEachOnError {
    Stop,
    Continue,
}

/// Repetition specification on a step (`StepDirective.for_each`) or child-flow fan-out
/// (`SpawnSubWorkflows.for_each`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForEachSpec {
    pub from_stage: String,
    pub max: u32,
    pub mode: ForEachMode,
    pub on_error: ForEachOnError,
}

/// Maximum number of distinct seats permitted on an Engine 10 multi-seat review step.
pub const MAX_SEATS: usize = 6;

/// Voting pass rule for multi-seat review steps (Engine 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewPassRule {
    Majority,
    All,
}

impl ReviewPassRule {
    /// Evaluates whether `votes` passes this rule for a panel of `seat_count` seats.
    /// Returns `false` if `seat_count == 0` or the vote total disagrees with `seat_count`.
    pub fn passes(self, votes: ReviewVotes, seat_count: usize) -> bool {
        let seats = seat_count as u64;
        if seats == 0 || votes.total() != seats {
            return false;
        }
        match self {
            ReviewPassRule::All => {
                u64::from(votes.approved) == seats && votes.rejected == 0 && votes.undecided == 0
            }
            ReviewPassRule::Majority => u64::from(votes.approved) * 2 > seats,
        }
    }
}

/// A single, disposable, task-specific work order.
///
/// **RAM only.** `compiled_brief`, `acceptance_checks`, `exact_calls` and `watermark_id` are
/// never persisted, logged or echoed over IPC; the driver drops the directive as soon as the
/// step's receipt is built. `Debug` is redacted so an accidental `{:?}` cannot leak them.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepDirective {
    pub step_id: String,
    pub step_seq: u32,
    pub stage_id: String,
    pub pack_version: String,
    pub workflow_version: String,
    pub role: Role,
    #[serde(default)]
    pub recommended_tier: ModelTier,
    pub compiled_brief: String,
    pub acceptance_checks: Vec<String>,
    #[serde(default)]
    pub exact_calls: Vec<ExactCall>,
    pub max_retries: u8,
    pub directive_hash: String,
    pub expires_at_ms: u64,
    pub watermark_id: String,
    /// D15-2: explicit review-vote operation flag so any specialist role extracts
    /// `review_approved` without requiring `Role::Reviewer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_vote: Option<bool>,
    /// D15-2 / v3: structured output schema identifier (e.g. `"review_vote"`,
    /// `"review_findings"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<String>,
    /// D15-2b: Brain-supplied final `tamma:` labels for `labels.write` (validated against
    /// `ALLOWED_TAMMA_LABELS`). Empty on older Brain servers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Optional high-level step kind passed through from the Brain cell/gateway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_kind: Option<StepKind>,
    /// Optional human-facing narration passed through from the Brain cell/gateway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<StepNarration>,
    /// Optional per-step timeout hint (milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Optional poll interval hint (milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
    /// Optional retry policy metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<StepRetryPolicy>,
    /// Optional approval policy metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<StepApprovalPolicy>,
    /// Earlier stage ids of the same workflow whose latest completed local outputs this step
    /// reads (`MAX_READS_STAGES = 8`, no duplicates, no self-reference). Outputs stay on the
    /// device and never travel through Brain.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads_stages: Vec<String>,
    /// Engine 8: expected `StepReceipt.report` field schema declared by the flow (left out when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<serde_json::Value>,
    /// Engine 8: hash-lock or hash-match rule declared by the flow (`lock` | `match`; left out when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<serde_json::Value>,
    /// Engine 7: repeat this step once per target read locally from `from_stage`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_each: Option<ForEachSpec>,
    /// Engine 9: client-side brief template (`{"fill": "..."}`) populated from local stage outputs/inputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief_fill: Option<serde_json::Value>,
    /// Engine 9: number of trailing calls executed after the main turn and reported in `StepReceipt.calls`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_calls: Option<u32>,
    /// Engine 10: distinct canonical roles for a multi-seat review step (1..=6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seats: Vec<CanonicalRole>,
    /// Engine 10: pass threshold (`majority` or `all`) for a multi-seat review step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<ReviewPassRule>,
    /// Engine 11: when `true`, the client counts targets produced locally and reports `StepReceipt.targets`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count_targets: Option<bool>,
    /// Engine 13: ordered prompt parts (`role`, `action`, `step`) delivered by Brain / Lite.
    /// Left out when the stage declares none; redacted in `Debug`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<StagePrompt>,
    /// The `action_outcome` values the cell takes for this step beyond `done`,
    /// `needs_approval` and `denied` (Tam-ma/tamma#893). Left out: none. Kept as strings, so a
    /// name this version does not know is ignored; see [`Self::accepts_action_outcome`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepts_action_outcomes: Vec<String>,
}

/// Engine 13 wire prompt structure on `StepDirective.prompt`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StagePrompt {
    pub parts: Vec<StagePromptPart>,
}

impl std::fmt::Debug for StagePrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagePrompt")
            .field("parts", &self.parts.len())
            .finish()
    }
}

/// One ordered prompt part inside [`StagePrompt::parts`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum StagePromptPart {
    Role {
        role: String,
        text: String,
    },
    Action {
        role: String,
        action: String,
        text: String,
    },
    Step {
        text: String,
    },
}

impl std::fmt::Debug for StagePromptPart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Role { role, text } => f
                .debug_struct("Role")
                .field("role", role)
                .field("text_len", &text.len())
                .finish(),
            Self::Action { role, action, text } => f
                .debug_struct("Action")
                .field("role", role)
                .field("action", action)
                .field("text_len", &text.len())
                .finish(),
            Self::Step { text } => f
                .debug_struct("Step")
                .field("text_len", &text.len())
                .finish(),
        }
    }
}

impl StagePromptPart {
    pub fn text(&self) -> &str {
        match self {
            Self::Role { text, .. } | Self::Action { text, .. } | Self::Step { text } => text,
        }
    }
}

/// Validates a prompt role or action identifier (1..=64 ASCII `[a-z0-9_-]`).
pub fn is_valid_prompt_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

impl StagePrompt {
    /// Validates Engine 13 invariants: 1..=8 parts, valid role/action names, 1..=64 KiB per part,
    /// <= 128 KiB total, and every `step` part's `text` equals `compiled_brief` byte-for-byte
    /// (including watermark — strip nothing).
    pub fn validate(&self, compiled_brief: &str) -> Result<(), &'static str> {
        if self.parts.is_empty() || self.parts.len() > MAX_STAGE_PROMPT_PARTS {
            return Err("stage prompt must contain 1 to 8 parts");
        }
        let mut total_bytes: usize = 0;
        for part in &self.parts {
            match part {
                StagePromptPart::Role { role, text } => {
                    if !is_valid_prompt_name(role) {
                        return Err("invalid role name in stage prompt");
                    }
                    if text.is_empty() || text.len() > MAX_STAGE_PROMPT_PART_BYTES {
                        return Err("stage prompt part text out of byte bounds");
                    }
                    total_bytes = total_bytes.saturating_add(text.len());
                }
                StagePromptPart::Action { role, action, text } => {
                    if !is_valid_prompt_name(role) || !is_valid_prompt_name(action) {
                        return Err("invalid role/action name in stage prompt");
                    }
                    if text.is_empty() || text.len() > MAX_STAGE_PROMPT_PART_BYTES {
                        return Err("stage prompt part text out of byte bounds");
                    }
                    total_bytes = total_bytes.saturating_add(text.len());
                }
                StagePromptPart::Step { text } => {
                    if text.is_empty() || text.len() > MAX_STAGE_PROMPT_PART_BYTES {
                        return Err("stage prompt step text out of byte bounds");
                    }
                    if text.as_bytes() != compiled_brief.as_bytes() {
                        return Err(
                            "stage prompt step part does not match directive brief byte-for-byte",
                        );
                    }
                    total_bytes = total_bytes.saturating_add(text.len());
                }
            }
        }
        if total_bytes > MAX_STAGE_PROMPT_TOTAL_BYTES {
            return Err("stage prompt total size exceeds 128 KiB");
        }
        Ok(())
    }
}

impl StepDirective {
    /// Whether the cell announces on this step that it takes `outcome`.
    pub fn accepts_action_outcome(&self, outcome: ActionOutcome) -> bool {
        self.accepts_action_outcomes
            .iter()
            .any(|name| name == outcome.as_str())
    }

    /// Whether this directive explicitly requests a review vote (`review_approved`) regardless
    /// of which specialist role runs the turn (D15-2).
    pub fn is_review_vote(&self) -> bool {
        self.review_vote == Some(true) || self.output_schema.as_deref() == Some("review_vote")
    }

    /// Whether this directive is a review operation whose turn output must be parsed for a
    /// verdict. The flow's declaration decides, not the role's name: explicit `review_vote` /
    /// `output_schema`, multi-seat `seats`, a review-progress field, or a `desktop-triage`
    /// review stage. A `Role::Reviewer` turn is a review only when its step declares no other
    /// answer ([`Self::declares_report`]), as steps did before they could declare one.
    pub fn is_review_operation(&self, turn_role: Role) -> bool {
        self.is_review_vote()
            || !self.seats.is_empty()
            || self.output_schema.as_deref() == Some("review_findings")
            || self.expects_review_progress().is_some()
            || (turn_role == Role::Reviewer && !self.declares_report())
            || crate::triage::is_desktop_triage_review_stage(&self.stage_id)
    }

    /// Whether the step's flow declares what its answer is, other than a review: an
    /// `output.report` that reads and names at least one field, with no review-progress field, or
    /// an `output_schema` that is not a review's. `output.local` alone says only what stays on
    /// this computer, not what the answer is.
    pub fn declares_report(&self) -> bool {
        let reports = crate::step_output::OutputContract::of(self)
            .is_ok_and(|c| c.is_some_and(|c| !c.fields.is_empty()));
        (reports && self.expects_review_progress().is_none())
            || self
                .output_schema
                .as_deref()
                .is_some_and(|s| !matches!(s, "" | "review_vote" | "review_findings"))
    }

    /// Returns the `StepReceipt.report` key name when `StepDirective.output` declares a
    /// Q-D3 review-progress field (accepting `"approved"`, `"progress"`, and `"stuck"`), under
    /// either `output.report` (Engine 8 contract shape) or top-level `output`.
    pub fn expects_review_progress(&self) -> Option<String> {
        let root = self.output.as_ref()?.as_object()?;
        let obj = root
            .get("report")
            .and_then(serde_json::Value::as_object)
            .unwrap_or(root);
        for (key, spec) in obj {
            if !is_valid_report_key(key) {
                continue;
            }
            let values = spec
                .as_array()
                .or_else(|| spec.get("values").and_then(serde_json::Value::as_array))
                .or_else(|| spec.get("enum").and_then(serde_json::Value::as_array));
            let Some(values) = values else {
                continue;
            };
            let has = |expected: &str| values.iter().any(|v| v.as_str() == Some(expected));
            if has("approved") && has("progress") && has("stuck") {
                return Some(key.clone());
            }
        }
        None
    }
}

impl std::fmt::Debug for StepDirective {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StepDirective")
            .field("step_id", &self.step_id)
            .field("step_seq", &self.step_seq)
            .field("stage_id", &self.stage_id)
            .field("role", &self.role)
            .field("recommended_tier", &self.recommended_tier)
            .field("exact_calls", &self.exact_calls.len())
            .finish_non_exhaustive()
    }
}

/// A typed, governed operation the client executes exactly as specified.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExactCall {
    ProviderTurn {
        role: Role,
        /// Deprecated on v3: ignored for model selection when `role` is present (D15-5).
        #[serde(default)]
        tier: ModelTier,
        allowed_tools: Vec<String>,
        /// Optional native turn budget (`None` = no limit). Omitted on the wire when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_turns: Option<u16>,
        /// Optional turn timeout hint (milliseconds).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        /// Optional registered skill id (D15-5), e.g. `"network-architecture"`.
        /// Loads `prompts/skills/<skill>.md` + output schema while keeping model lookup
        /// strictly on `role` (never adding extra Settings roles).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skill: Option<String>,
    },
    VerifyGate {
        gate_id: String,
        required_checks: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        checks: Vec<VerifyCheckSpec>,
    },
    GitAction {
        action_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_ref: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allow_detached: Option<bool>,
    },
    McpTool {
        server: String,
        tool: String,
        args_schema_ref: String,
    },
    /// File (or reuse, by exact title) a tracker issue for deferred review findings (#745).
    FileIssue(FileIssueCall),
    /// Deterministic local repository probes (e.g. git_status, check_discovery, hygiene_scan).
    ProjectProbe { probes: Vec<String> },
    /// Governed repository hygiene action (`scan`, `propose`, `apply`).
    HygieneAction { action: HygieneActionKind },
    /// Deterministic done-check fact collection.
    DoneFacts { checks: Vec<String> },
    /// Governed bookkeeping / issue-tracker action (`{"type":"tracker_action","action":"<key>"}`).
    /// Tolerates optional `params` for forward compatibility with engine 9+.
    TrackerAction {
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        params: Option<serde_json::Value>,
    },
}

/// The `file_issue` exact call. Every text in it is untrusted: the body is posted as given,
/// with nothing added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileIssueCall {
    /// `known-issue` | `tech-debt`.
    pub kind: String,
    /// One line. With the project it names the hidden marker a filing is reused by.
    pub title: String,
    pub body: String,
    /// The kind label and `tamma:p0`..`tamma:p3`.
    pub labels: Vec<String>,
    pub doc_location_hint: String,
    pub code_comment: FileIssueCodeComment,
    /// `backlog` | `fix_next`.
    pub when: String,
    pub finding_ids: Vec<String>,
}

/// Where a code comment `<PREFIX> #<number>: …` goes, when the project documents issues so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileIssueCodeComment {
    /// `KNOWN ISSUE` | `TECH-DEBT`.
    pub prefix: String,
    /// `file:line` sites, when known.
    pub sites: Vec<String>,
}

/// The kinds, labels, whens, prefixes and doc locations the `file_issue` call and receipt use.
pub mod file_issue {
    pub const STAGE: &str = "file_issue";
    /// The approval key the client's own action matrix and dial decide.
    pub const ACTION_KEY: &str = "file_issue";
    pub const KNOWN_ISSUE: &str = "known-issue";
    pub const TECH_DEBT: &str = "tech-debt";
    pub const BACKLOG: &str = "backlog";
    pub const FIX_NEXT: &str = "fix_next";
    pub const KNOWN_ISSUE_PREFIX: &str = "KNOWN ISSUE";
    pub const TECH_DEBT_PREFIX: &str = "TECH-DEBT";
    pub const DOC_LOCATIONS: [&str; 6] = [
        "dev_bugs",
        "wiki",
        "code_comment",
        "changelog",
        "pr_body",
        "none",
    ];
    pub const UNSUPPORTED: &str = "unsupported";
    pub const MAX_TITLE_CHARS: usize = 200;
    pub const MAX_BODY_CHARS: usize = 8_000;
    pub const MAX_URL_CHARS: usize = 2_048;
}

impl FileIssueCall {
    /// The call holds only values the cell can send: a known kind with its label and prefix, a
    /// `tamma:pN` label, a known `when`, and a title and body within the cell's limits. A call
    /// outside them is never filed.
    pub fn is_valid(&self) -> bool {
        use file_issue::*;
        let (label, prefix) = match self.kind.as_str() {
            KNOWN_ISSUE => (KNOWN_ISSUE, KNOWN_ISSUE_PREFIX),
            TECH_DEBT => (TECH_DEBT, TECH_DEBT_PREFIX),
            _ => return false,
        };
        let title = self.title.trim();
        !title.is_empty()
            && title.chars().count() <= MAX_TITLE_CHARS
            && !title.chars().any(char::is_control)
            && self.body.chars().count() <= MAX_BODY_CHARS
            && matches!(self.when.as_str(), BACKLOG | FIX_NEXT)
            && self.code_comment.prefix == prefix
            && self.labels.iter().any(|l| l == label)
            && self.labels.iter().all(|l| {
                l == label
                    || matches!(
                        l.as_str(),
                        "tamma:p0" | "tamma:p1" | "tamma:p2" | "tamma:p3"
                    )
            })
            && self.labels.len() == 2
    }
}

/// The issue a `file_issue` step filed or reused (required with `action_outcome: done`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FiledIssue {
    pub number: u64,
    /// The issue's web page; none for an issue kept in the repository's own file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub reused: bool,
    /// `dev_bugs` | `wiki` | `code_comment` | `changelog` | `pr_body` | `none`.
    pub doc_location: String,
}

impl FiledIssue {
    /// What the cell accepts: a positive number, a known doc location, an http(s) url if any.
    pub fn is_valid(&self) -> bool {
        self.number > 0
            && self.number <= i32::MAX as u64
            && file_issue::DOC_LOCATIONS.contains(&self.doc_location.as_str())
            && self.url.as_deref().is_none_or(|u| {
                u.len() <= file_issue::MAX_URL_CHARS
                    && (u.starts_with("https://") || u.starts_with("http://"))
                    && !u.chars().any(|c| c.is_control() || c.is_whitespace())
            })
    }
}

/// The run to start after delivery for a deferral filed with `when: fix_next`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowUp {
    pub issue_number: u64,
    #[serde(default)]
    pub when: String,
    /// `<run_id>.follow-up.<issue_number>`.
    pub run_id: String,
}

/// Review findings a run deferred, as its `complete` body reports them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deferral {
    /// `known_issue` | `tech_debt`.
    pub kind: String,
    /// `backlog` | `fix_next`.
    pub when: String,
    /// `orchestrator` | `person`.
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(default)]
    pub finding_ids: Vec<String>,
    #[serde(default)]
    pub filed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_filed_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_url: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_location: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up: Option<FollowUp>,
}

impl ExactCall {
    /// Stable kind name (`provider_turn`, `verify_gate`, `git_action`, `mcp_tool`).
    pub const fn kind(&self) -> &'static str {
        match self {
            ExactCall::ProviderTurn { .. } => "provider_turn",
            ExactCall::VerifyGate { .. } => "verify_gate",
            ExactCall::GitAction { .. } => "git_action",
            ExactCall::McpTool { .. } => "mcp_tool",
            ExactCall::FileIssue(_) => "file_issue",
            ExactCall::ProjectProbe { .. } => "project_probe",
            ExactCall::HygieneAction { .. } => "hygiene_action",
            ExactCall::DoneFacts { .. } => "done_facts",
            ExactCall::TrackerAction { .. } => "tracker_action",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptStatus {
    Succeeded,
    Failed,
    NeedsRevision,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    Plan,
    Patch,
    Review,
    TestReport,
    Summary,
    Other,
}

/// Digest of an artifact produced by a step. Never the artifact itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSummary {
    pub kind: DocumentKind,
    /// Lowercase hex SHA-256 of the artifact bytes.
    pub sha256: String,
    pub byte_len: u64,
    #[serde(default, skip_serializing_if = "unknown_document_label")]
    pub summary: String,
}

/// Only locally defined labels and reason codes may be serialized, including
/// when a caller constructs an evaluation directly instead of using the driver.
fn unknown_document_label(label: &str) -> bool {
    !matches!(
        label,
        "planning result"
            | "implementation result"
            | "review result"
            | "verification result"
            | "step result"
    )
}

pub(crate) fn receipt_reason(value: &str) -> Option<&str> {
    match value {
        "cancelled"
        | "review.missing_verdict"
        | "governance.denied"
        | "inputs.missing"
        | "inputs.stage_missing"
        | "inputs.stage_truncated"
        | "inputs.invalid_reads_stages"
        | "provider_turn.no_provider_hub"
        | "provider_turn.no_workspace"
        | "provider_turn.failed"
        | "provider_turn.no_route"
        | "provider_turn.restrictions_unenforced"
        | "provider_turn.invalid_turn_budget"
        | "provider_turn.invalid_tool_allowlist"
        | "provider_turn.tool_unavailable"
        | "provider_turn.unknown_skill"
        | "prompt.template_invalid"
        | "verify_gate.no_workspace"
        | "verify_gate.unknown_check"
        | "verify_gate.cancelled"
        | "verify_gate.changed_checkout"
        | "git_action.requires_approval"
        | "git_action.no_workspace"
        | "git_action.failed"
        | "git_action.nothing_to_commit"
        | "git_action.commit_lost"
        | "git_action.sync_conflict"
        | "git_action.no_remote"
        | "git_action.merged_locally_no_pr"
        | "git_action.local_branch_ready"
        | "git_action.premerge_failed"
        | "mcp_tool.not_approved"
        | "git_action.no_executor"
        | "verify_gate.no_executor"
        | "provider_turn.no_executor"
        | "mcp_tool.no_executor"
        | "step.failed"
        // Desktop refused the run's edit of the project's own tests (the server's spelling, as
        // in its closed refusal codes), or has no recorded base commit to compare them with.
        | "existing_tests_edited"
        | "no_base_commit"
        // `file_issue`: a client that cannot file issues says `unsupported` (Tamma #745).
        | "unsupported"
        | "file_issue.failed"
        | "file_issue.no_permission"
        | "file_issue.no_token"
        | "file_issue.invalid_call"
        | "tracker_action.unknown_action"
        | "tracker_action.unsupported"
        | "tracker_action.denied"
        | "tracker_action.failed"
        | "project_probe.unsupported"
        | "hygiene_action.unsupported"
        | "done_facts.unsupported"
        // Engine 8 (`output`, `hash`): the cell's own reasons, for a step whose report did not
        // fit after its repair turn, whose output could not be hashed, or whose locked output
        // changed before it ran.
        | "output_invalid"
        | "hash_missing"
        | "hash_changed" => Some(value),
        // The `git-commit-push` / `repo-hygiene` step and run outcomes (REPO-HYGIENE-CONTRACT).
        v if is_hygiene_outcome(v) => Some(value),
        _ => None,
    }
}

/// Every `git-commit-push` and `repo-hygiene` step, with the outcomes it may report
/// (`docs/spec/REPO-HYGIENE-CONTRACT.md`). Nothing else is accepted in a [`HygieneReceipt`].
pub const HYGIENE_STEPS: &[(&str, &str, &[&str])] = &[
    (
        "git-commit-push",
        "stage",
        &["staged", "nothing-to-commit", "failed"],
    ),
    (
        "git-commit-push",
        "hygiene-check",
        &[
            "clean",
            "gaps-found",
            "secret-staged",
            "secret-tracked",
            "failed",
        ],
    ),
    (
        "git-commit-push",
        "approve",
        &["not-needed", "waiting-approval", "approved", "declined"],
    ),
    ("git-commit-push", "commit", &["committed", "failed"]),
    (
        "git-commit-push",
        "push",
        &[
            "pushed",
            "not-requested",
            "blocked-secret",
            "no-remote",
            "failed",
        ],
    ),
    ("git-commit-push", "report", &["reported"]),
    (
        "repo-hygiene",
        "hygiene-check",
        &[
            "clean",
            "gaps-found",
            "secret-staged",
            "secret-tracked",
            "failed",
        ],
    ),
    (
        "repo-hygiene",
        "propose",
        &["proposed", "nothing-to-propose"],
    ),
    (
        "repo-hygiene",
        "approve",
        &["not-needed", "waiting-approval", "approved", "declined"],
    ),
    ("repo-hygiene", "apply", &["applied", "skipped", "failed"]),
    ("repo-hygiene", "report", &["reported"]),
];

/// The run outcomes (`waiting-approval` is a paused status).
pub const HYGIENE_RUN_OUTCOMES: &[&str] = &[
    "committed",
    "pushed",
    "nothing-to-commit",
    "blocked-secret",
    "waiting-approval",
    "declined",
    "failed",
    "clean",
    "fixed",
    "needs-you",
    "secret-tracked-rotate",
];

fn is_hygiene_outcome(value: &str) -> bool {
    HYGIENE_RUN_OUTCOMES.contains(&value)
        || HYGIENE_STEPS
            .iter()
            .any(|(_, _, outcomes)| outcomes.contains(&value))
}

/// Counts per category in a [`HygieneReceipt`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HygieneCounts {
    pub secret: u64,
    pub generated: u64,
    pub local: u64,
}

/// A `git-commit-push` / `repo-hygiene` step receipt: the contract's only shape. Categories,
/// counts, step ids, outcomes and the opaque run id; never a path, file name, glob pattern,
/// diff, digest of a path or commit message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HygieneReceipt {
    pub workflow_id: String,
    /// The Desktop run id (`wf-<uuid v7>`), the only id Brain holds.
    pub run_id: String,
    pub step_id: String,
    pub outcome: String,
    pub counts: HygieneCounts,
    pub rules_added: u64,
    pub files_untracked: u64,
}

impl HygieneReceipt {
    /// The receipt when every string is one of the contract's; `None` otherwise.
    pub fn sanitize(self) -> Option<Self> {
        let known = HYGIENE_STEPS.iter().any(|(w, s, outcomes)| {
            *w == self.workflow_id
                && *s == self.step_id
                && outcomes.contains(&self.outcome.as_str())
        });
        let id = self.run_id.strip_prefix("wf-").unwrap_or(&self.run_id);
        let run_id_ok = uuid::Uuid::parse_str(id).is_ok_and(|u| u.get_version_num() == 7)
            && self.run_id.len() <= 64;
        (known && run_id_ok).then_some(self)
    }

    /// Parses and sanitizes one receipt (unknown fields and unknown strings are refused).
    pub fn from_value(v: serde_json::Value) -> Option<Self> {
        serde_json::from_value::<Self>(v).ok()?.sanitize()
    }
}

fn omit_notes(notes: &Option<String>) -> bool {
    notes.as_deref().is_none_or(|s| {
        s.len() > limits::MAX_NOTES_CHARS
            || !s.split("; ").all(|code| receipt_reason(code).is_some())
    })
}

pub use crate::triage::TriageReceipt;

/// The delivery action keys a v2 workflow requests (one action per stage).
pub const DELIVERY_ACTION_KEYS: [&str; 3] = ["push", "open_pull_request", "merge"];

/// Whether `key` is one of [`DELIVERY_ACTION_KEYS`].
pub fn is_delivery_action(key: &str) -> bool {
    DELIVERY_ACTION_KEYS.contains(&key)
}

/// What happened to a requested delivery action once the person's autonomy setting was applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionOutcome {
    /// Allowed (or already approved) and run.
    Done,
    /// Needs the person's approval first; the workflow waits for it.
    NeedsApproval,
    /// Refused; the workflow takes its fallback (not a run failure).
    Denied,
    /// A `commit` stage found nothing to commit (Tam-ma/tamma#893): never `done`. Sent only for
    /// a step that announces it ([`StepDirective::accepts_action_outcomes`]).
    NothingToDo,
}

impl ActionOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            ActionOutcome::Done => "done",
            ActionOutcome::NeedsApproval => "needs_approval",
            ActionOutcome::Denied => "denied",
            ActionOutcome::NothingToDo => "nothing_to_do",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "done" => Some(ActionOutcome::Done),
            "needs_approval" => Some(ActionOutcome::NeedsApproval),
            "denied" => Some(ActionOutcome::Denied),
            "nothing_to_do" => Some(ActionOutcome::NothingToDo),
            _ => None,
        }
    }
}

/// Only the three delivery action keys ever leave this machine.
fn omit_action_key(key: &Option<String>) -> bool {
    key.as_deref().is_none_or(|k| !is_delivery_action(k))
}

fn omit_triage(triage: &Option<TriageReceipt>) -> bool {
    triage.as_ref().and_then(TriageReceipt::sanitize).is_none()
}

/// Compact outcome report for the step that was just executed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepReceipt {
    pub status: ReceiptStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<DocumentSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lint_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_approved: Option<bool>,
    /// Sync stage: `true` when syncing moved the branch head or the base the run is checked
    /// against (the server then verifies again), `false` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<bool>,
    #[serde(default, skip_serializing_if = "omit_notes")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_summaries: Vec<ChildRunSummary>,
    #[serde(default, skip_serializing_if = "omit_triage")]
    pub triage: Option<TriageReceipt>,
    /// v2 delivery stages: what happened to the requested action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_outcome: Option<ActionOutcome>,
    /// The delivery action `action_outcome` is about (`push`, `open_pull_request`, `merge`).
    #[serde(default, skip_serializing_if = "omit_action_key")]
    pub action_key: Option<String>,
    /// `desktop-requirements` stages: the verdict, the questions, whether new ones came up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requirements: Option<RequirementsReceipt>,
    /// `desktop-debug` stages: closed values, opaque hypothesis ids and check counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug: Option<crate::devruns::DebugReceipt>,
    /// `desktop-coding` stages: Desktop's own test counts, the red tests' hash, the checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding: Option<crate::devruns::CodingReceipt>,
    /// Review stages (self-review): every finding as an id and two closed values. The id is
    /// model-written but cleaned to at most 32 characters of `[A-Za-z0-9_-]`; no other text is
    /// sent. The cell blocks only on a security finding or a major one tied to an acceptance
    /// criterion, the plan or a regression, and keeps the rest as notes (Tamma PR #739). The
    /// list is built by `tamma_workflows::devruns::receipt::read_review_issues`, which keeps it
    /// within the cell's limits (32 entries, 32 characters a field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_issues: Option<Vec<ReviewIssueRef>>,
    /// `file_issue` stage: the issue filed or reused (with `action_outcome: done`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filed_issue: Option<FiledIssue>,
    /// The role the hub admitted this step's AI turn as (D15-1 / D15-2): read from the dispatch
    /// that ran it (`ProviderHub::run_turn_streaming` → `run_turn_inner` admission, the last
    /// attempt after any failover), never copied from the directive. Omitted (`None`) on
    /// deterministic or bookkeeping steps, which run no provider turn; that step's logical owner
    /// is catalog metadata, not a receipt field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executed_role: Option<CanonicalRole>,
    /// Closed acceptance-criteria counts (`criteria`, `met`, `unmet`, `untested`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<AcceptanceCounts>,
    /// Closed-vocabulary step outcome key for declarative `routes` (`^[a-z][a-z0-9_-]{0,31}$`).
    /// Malformed or free-text values are omitted at serialization time so they never cross the wire.
    #[serde(default, skip_serializing_if = "omit_receipt_result")]
    pub result: Option<String>,
    /// Engine 8: closed structured step report (`{name: value}`: enum token, count, bool, or
    /// lowercase 64-hex sha256; never free text). Invalid entries are stripped at serialization.
    #[serde(
        default,
        skip_serializing_if = "omit_report_map",
        serialize_with = "serialize_valid_report_map"
    )]
    pub report: std::collections::BTreeMap<String, ReportValue>,
    /// Closed map of named SHA-256 hashes (at most 4 entries; keys match
    /// [`is_valid_receipt_result`], values are lowercase 64-hex SHA-256). Invalid entries are
    /// stripped at serialization time so free text never crosses the wire.
    #[serde(
        default,
        skip_serializing_if = "omit_receipt_hashes",
        serialize_with = "serialize_valid_hashes"
    )]
    pub hashes: std::collections::BTreeMap<String, String>,
    /// Engine 7/11: per-target outcomes for a `for_each` step or child-flow fan-out.
    /// `Some(vec![])` serializes explicitly as `"items": []`; `None` omits the key (non-`for_each`
    /// steps must omit `items` or the cell returns `400 unexpected_items`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<ItemOutcome>>,
    /// Engine 9: per-call outcomes (`call-0..N`) for steps with `after_calls`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<Vec<CallResult>>,
    /// Engine 9: closed step-level failure reason code (e.g. `fill_too_long`, `missing_stage_output`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    /// Engine 10: seat vote tally (`approved + rejected + undecided == seats.len()`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub votes: Option<ReviewVotes>,
    /// Engine 11: local target count (0..=1_000_000) reported when `count_targets` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets: Option<u32>,
}

/// Per-target execution status in [`StepReceipt::items`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    Succeeded,
    Failed,
    Skipped,
    Unknown,
}

/// One target's outcome in [`StepReceipt::items`] (`target-0..N`, no gaps or repeats).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemOutcome {
    pub id: String,
    pub status: ItemStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

/// Reason codes that ALWAYS classify a `for_each` item as [`ItemStatus::Unknown`].
pub const FOR_EACH_UNKNOWN_REASONS: [&str; 5] = [
    "cancelled",
    "interrupted",
    "timed_out",
    "unreachable",
    "unknown_state",
];

/// Closed allowlist of `ItemOutcome.reason_code` values accepted by the Brain cell.
pub const FOR_EACH_REASON_CODES: [&str; 14] = [
    "failed",
    "skipped_after_failure",
    "approval_denied",
    "plan_changed",
    "missing_stage_output",
    "truncated_stage_output",
    "cancelled",
    "interrupted",
    "timed_out",
    "unreachable",
    "governance_denied",
    "unknown_state",
    "too_many_items",
    "merge_conflict",
];

/// Parses a canonical `target-<index>` wire identifier (no leading zeros except `target-0`).
pub fn parse_target_id(id: &str) -> Option<usize> {
    let suffix = id.strip_prefix("target-")?;
    if suffix.is_empty() || (suffix.len() > 1 && suffix.starts_with('0')) {
        return None;
    }
    if !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse::<usize>().ok()
}

/// Validates outbound `StepReceipt.items` invariants before sending a receipt to the Brain:
/// - every `id` is a unique canonical `target-<k>` (and for step `for_each` where
///   `require_contiguous` is true, indices form the exact gapless set `0..items.len()`);
/// - `succeeded` MUST omit `reason_code`;
/// - every non-`succeeded` item MUST carry a closed `reason_code` from [`FOR_EACH_REASON_CODES`];
/// - `cancelled`, `interrupted`, `timed_out`, `unreachable`, and `unknown_state` MUST carry
///   [`ItemStatus::Unknown`].
pub fn validate_outbound_items(
    items: &[ItemOutcome],
    require_contiguous: bool,
) -> Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();
    for item in items {
        let Some(idx) = parse_target_id(&item.id) else {
            return Err(format!("invalid for_each target id `{}`", item.id));
        };
        if !seen.insert(idx) {
            return Err(format!("duplicate for_each target id `{}`", item.id));
        }
        match item.status {
            ItemStatus::Succeeded => {
                if item.reason_code.is_some() {
                    return Err(format!(
                        "succeeded target `{}` must not carry a reason_code",
                        item.id
                    ));
                }
            }
            ItemStatus::Failed | ItemStatus::Skipped | ItemStatus::Unknown => {
                let Some(code) = item.reason_code.as_deref() else {
                    return Err(format!(
                        "non-succeeded target `{}` must carry a reason_code",
                        item.id
                    ));
                };
                if !FOR_EACH_REASON_CODES.contains(&code) {
                    return Err(format!(
                        "target `{}` carries unknown reason_code `{code}`",
                        item.id
                    ));
                }
                if FOR_EACH_UNKNOWN_REASONS.contains(&code) && item.status != ItemStatus::Unknown {
                    return Err(format!(
                        "target `{}` with reason_code `{code}` must have status `unknown`",
                        item.id
                    ));
                }
            }
        }
    }
    if require_contiguous {
        for expected in 0..items.len() {
            if !seen.contains(&expected) {
                return Err(format!(
                    "for_each items must cover target-0..{} without gaps (missing target-{expected})",
                    items.len()
                ));
            }
        }
    }
    Ok(())
}

impl ItemOutcome {
    /// Builds a succeeded target outcome (`reason_code` is always omitted on `succeeded`).
    pub fn succeeded(index: usize) -> Self {
        Self {
            id: format!("target-{index}"),
            status: ItemStatus::Succeeded,
            reason_code: None,
        }
    }

    /// Builds a non-succeeded target outcome, enforcing the Engine 7 wire invariants:
    /// - `reason_code` is always present for non-succeeded statuses and omitted for `succeeded`;
    /// - `cancelled`, `interrupted`, `timed_out`, `unreachable`, and `unknown_state` always emit
    ///   [`ItemStatus::Unknown`].
    pub fn with_reason(index: usize, status: ItemStatus, reason_code: &str) -> Self {
        if status == ItemStatus::Succeeded {
            return Self::succeeded(index);
        }
        let code = if is_valid_receipt_result(reason_code) {
            reason_code
        } else {
            "failed"
        };
        let normalized_status = if FOR_EACH_UNKNOWN_REASONS.contains(&code) {
            ItemStatus::Unknown
        } else {
            status
        };
        Self {
            id: format!("target-{index}"),
            status: normalized_status,
            reason_code: Some(code.to_owned()),
        }
    }
}

/// Outcome of one trailing call in [`StepReceipt::calls`] (Engine 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterCallStatus {
    Done,
    NeedsApproval,
    Denied,
    Skipped,
    Failed,
    Unknown,
}

/// One call entry in [`StepReceipt::calls`] (`call-0..N`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallResult {
    pub id: String,
    pub status: AfterCallStatus,
}

/// Parses a canonical `call-<index>` wire identifier (no leading zeros except `call-0`).
pub fn parse_call_id(id: &str) -> Option<usize> {
    let suffix = id.strip_prefix("call-")?;
    if suffix.is_empty() || (suffix.len() > 1 && suffix.starts_with('0')) {
        return None;
    }
    if !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse::<usize>().ok()
}

/// Validates outbound `StepReceipt.calls` invariants (`call-0..N`, no gaps or duplicates).
pub fn validate_outbound_calls(calls: &[CallResult]) -> Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();
    for call in calls {
        let Some(idx) = parse_call_id(&call.id) else {
            return Err(format!("invalid after_calls id `{}`", call.id));
        };
        if !seen.insert(idx) {
            return Err(format!("duplicate after_calls id `{}`", call.id));
        }
    }
    for expected in 0..calls.len() {
        if !seen.contains(&expected) {
            return Err(format!(
                "after_calls must cover call-0..{} without gaps (missing call-{expected})",
                calls.len()
            ));
        }
    }
    Ok(())
}

/// Multi-seat review vote tally in [`StepReceipt::votes`] (Engine 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReviewVotes {
    pub approved: u32,
    pub rejected: u32,
    pub undecided: u32,
}

impl ReviewVotes {
    /// Total seats accounted for across approved, rejected, and undecided votes.
    pub const fn total(self) -> u64 {
        (self.approved as u64) + (self.rejected as u64) + (self.undecided as u64)
    }
}

/// Validates outbound `StepReceipt.votes` invariants before crossing the Brain wire.
///
/// Enforces:
/// - Total votes in `1..=MAX_SEATS` (never empty or above the 6-seat cap).
/// - `result == Some("approved")` must satisfy at least one supported pass rule
///   (`approved * 2 > total`, since `Majority` is strictly weaker than `All`).
/// - `result == Some("rejected")` must fail at least one supported pass rule
///   (`approved < total`, since unanimous approval passes both `Majority` and `All`).
pub fn validate_outbound_votes(votes: ReviewVotes, result: Option<&str>) -> Result<(), String> {
    let total = votes.total();
    if total == 0 || total > MAX_SEATS as u64 {
        return Err(format!("votes total ({total}) must be in 1..={MAX_SEATS}"));
    }
    match result {
        Some("approved") => {
            if u64::from(votes.approved) * 2 <= total {
                return Err(format!(
                    "votes result `approved` requires a majority ({}/{} approved)",
                    votes.approved, total
                ));
            }
            Ok(())
        }
        Some("rejected") => {
            if u64::from(votes.approved) >= total {
                return Err(format!(
                    "votes result `rejected` is inconsistent with unanimous approval ({}/{})",
                    votes.approved, total
                ));
            }
            Ok(())
        }
        other => Err(format!(
            "votes require result `approved` or `rejected` (got `{}`)",
            other.unwrap_or("<none>")
        )),
    }
}

/// Maximum number of entries serialized in [`StepReceipt::report`] or [`StartRunRequest::inputs`].
pub const MAX_REPORT_FIELDS: usize = 32;

/// Closed scalar value for Engine 8 [`StepReceipt::report`] and [`StartRunRequest::inputs`]:
/// boolean, non-negative integer count, closed lowercase enum token, or lowercase 64-hex SHA-256.
/// Never arbitrary free text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ReportValue {
    Bool(bool),
    Count(u64),
    Text(String),
}

impl ReportValue {
    /// True iff this value is a closed scalar permitted on the Brain wire.
    pub fn is_valid(&self) -> bool {
        match self {
            ReportValue::Bool(_) | ReportValue::Count(_) => true,
            ReportValue::Text(s) => is_closed_report_token(s) || is_valid_sha256_hex_token(s),
        }
    }
}

/// Validates a report/input field name (`^[a-z][a-z0-9_.-]{0,63}$`).
pub fn is_valid_report_key(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_lowercase()
        && bytes[1..].iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
}

/// Validates a closed lowercase enum token (`^[a-z0-9][a-z0-9_.:-]{0,63}$`).
pub fn is_closed_report_token(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..].iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.' | b':')
        })
}

/// Validates a lowercase 64-hex SHA-256 digest token.
pub fn is_valid_sha256_hex_token(s: &str) -> bool {
    is_valid_sha256_hex(s)
}

fn omit_report_map(map: &std::collections::BTreeMap<String, ReportValue>) -> bool {
    !map.iter()
        .any(|(k, v)| is_valid_report_key(k) && v.is_valid())
}

fn serialize_valid_report_map<S: serde::Serializer>(
    map: &std::collections::BTreeMap<String, ReportValue>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeMap;
    let valid: Vec<(&String, &ReportValue)> = map
        .iter()
        .filter(|(k, v)| is_valid_report_key(k) && v.is_valid())
        .take(MAX_REPORT_FIELDS)
        .collect();
    let mut ser = serializer.serialize_map(Some(valid.len()))?;
    for (k, v) in valid {
        ser.serialize_entry(k, v)?;
    }
    ser.end()
}

/// Maximum number of named SHA-256 digests carried on [`StepReceipt::hashes`].
pub const MAX_RECEIPT_HASHES: usize = 4;

fn omit_receipt_result(r: &Option<String>) -> bool {
    r.as_deref().is_none_or(|s| !is_valid_receipt_result(s))
}

fn omit_receipt_hashes(h: &std::collections::BTreeMap<String, String>) -> bool {
    !h.iter()
        .any(|(k, v)| is_valid_receipt_result(k) && is_valid_sha256_hex(v))
}

fn serialize_valid_hashes<S: serde::Serializer>(
    h: &std::collections::BTreeMap<String, String>,
    s: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeMap;
    let valid: Vec<(&String, &String)> = h
        .iter()
        .filter(|(k, v)| is_valid_receipt_result(k) && is_valid_sha256_hex(v))
        .take(MAX_RECEIPT_HASHES)
        .collect();
    let mut map = s.serialize_map(Some(valid.len()))?;
    for (k, v) in valid {
        map.serialize_entry(k, v)?;
    }
    map.end()
}

/// Validates a lowercase 64-hex SHA-256 digest string.
pub fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Validates a closed-vocabulary [`StepReceipt::result`] key (`^[a-z][a-z0-9_-]{0,31}$`).
pub fn is_valid_receipt_result(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

/// Closed acceptance-criteria counts reported on a [`StepReceipt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceCounts {
    pub criteria: u32,
    pub met: u32,
    pub unmet: u32,
    pub untested: u32,
}

/// One review finding on the wire: the cell's `ReviewIssueRef` (`id`, `severity`, `category`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewIssueRef {
    pub id: String,
    pub severity: String,
    pub category: String,
}

/// `desktop-requirements` step results: `assess` reports `verdict`, `ask` reports
/// `questions`, `incorporate` reports `new_questions`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequirementsReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<RequirementsVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<WaitQuestion>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_questions: Option<bool>,
    /// `assess`: a bug whose cause is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause_unknown: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementsVerdict {
    Proceed,
    Clarify,
    Escalate,
}

/// One question of a wait, with its suggested answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitQuestion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub text: String,
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildOutcome {
    Completed,
    Escalated,
    Halted,
}

impl ChildOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            ChildOutcome::Completed => "completed",
            ChildOutcome::Escalated => "escalated",
            ChildOutcome::Halted => "halted",
        }
    }
}

/// Completion receipt of a child run, returned to the parent at fan-in. `completion_proof` is
/// the child's final `run_token` from its terminal `next-step` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildRunSummary {
    pub child_run_id: String,
    pub outcome: ChildOutcome,
    pub completion_proof: String,
    /// Opaque random id referencing the child's local summary (no summary text crosses Brain).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextStepRequest {
    pub run_token: String,
    pub step_seq: u32,
    pub stage_id: String,
    pub receipt: StepReceipt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextStepResponse {
    pub protocol_version: String,
    pub run_token: String,
    pub decision: Decision,
}

/// Optional body of a `not_delivered` decision (`{"reason_code": "undo_failed"}`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NotDeliveredBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

/// What the client must do next.
// One is held at a time, and most are the largest variant.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Execute(StepDirective),
    Complete(RunSummary),
    /// Engine 9: terminal non-delivery decision; `body` is omitted unless carrying a closed
    /// `reason_code` (such as `"undo_failed"`).
    NotDelivered(Option<NotDeliveredBody>),
    Escalate(EscalationDirective),
    Halt(HaltReason),
    SpawnSubWorkflows(SpawnSubWorkflows),
    /// v2, non-terminal: the run waits for the person's answer via `POST /v1/workflows/respond`.
    AwaitHuman(AwaitHumanDirective),
}

impl Serialize for Decision {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self {
            Decision::Execute(body) => {
                let mut m = serializer.serialize_map(Some(2))?;
                m.serialize_entry("kind", "execute")?;
                m.serialize_entry("body", body)?;
                m.end()
            }
            Decision::Complete(body) => {
                let mut m = serializer.serialize_map(Some(2))?;
                m.serialize_entry("kind", "complete")?;
                m.serialize_entry("body", body)?;
                m.end()
            }
            Decision::NotDelivered(None) => {
                let mut m = serializer.serialize_map(Some(1))?;
                m.serialize_entry("kind", "not_delivered")?;
                m.end()
            }
            Decision::NotDelivered(Some(body)) => {
                let mut m = serializer.serialize_map(Some(2))?;
                m.serialize_entry("kind", "not_delivered")?;
                m.serialize_entry("body", body)?;
                m.end()
            }
            Decision::Escalate(body) => {
                let mut m = serializer.serialize_map(Some(2))?;
                m.serialize_entry("kind", "escalate")?;
                m.serialize_entry("body", body)?;
                m.end()
            }
            Decision::Halt(body) => {
                let mut m = serializer.serialize_map(Some(2))?;
                m.serialize_entry("kind", "halt")?;
                m.serialize_entry("body", body)?;
                m.end()
            }
            Decision::SpawnSubWorkflows(body) => {
                let mut m = serializer.serialize_map(Some(2))?;
                m.serialize_entry("kind", "spawn_sub_workflows")?;
                m.serialize_entry("body", body)?;
                m.end()
            }
            Decision::AwaitHuman(body) => {
                let mut m = serializer.serialize_map(Some(2))?;
                m.serialize_entry("kind", "await_human")?;
                m.serialize_entry("body", body)?;
                m.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Decision {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct RawDecision {
            kind: String,
            #[serde(default)]
            body: Option<serde_json::Value>,
        }
        let raw = RawDecision::deserialize(deserializer)?;
        let require_body =
            |body: Option<serde_json::Value>| -> Result<serde_json::Value, D::Error> {
                body.ok_or_else(|| serde::de::Error::missing_field("body"))
            };
        match raw.kind.as_str() {
            "execute" => serde_json::from_value(require_body(raw.body)?)
                .map(Decision::Execute)
                .map_err(serde::de::Error::custom),
            "complete" => serde_json::from_value(require_body(raw.body)?)
                .map(Decision::Complete)
                .map_err(serde::de::Error::custom),
            "not_delivered" => match raw.body {
                None | Some(serde_json::Value::Null) => Ok(Decision::NotDelivered(None)),
                Some(v) => serde_json::from_value(v)
                    .map(|b| Decision::NotDelivered(Some(b)))
                    .map_err(serde::de::Error::custom),
            },
            "escalate" => serde_json::from_value(require_body(raw.body)?)
                .map(Decision::Escalate)
                .map_err(serde::de::Error::custom),
            "halt" => serde_json::from_value(require_body(raw.body)?)
                .map(Decision::Halt)
                .map_err(serde::de::Error::custom),
            "spawn_sub_workflows" => serde_json::from_value(require_body(raw.body)?)
                .map(Decision::SpawnSubWorkflows)
                .map_err(serde::de::Error::custom),
            "await_human" => serde_json::from_value(require_body(raw.body)?)
                .map(Decision::AwaitHuman)
                .map_err(serde::de::Error::custom),
            other => Err(serde::de::Error::unknown_variant(
                other,
                &[
                    "execute",
                    "complete",
                    "not_delivered",
                    "escalate",
                    "halt",
                    "spawn_sub_workflows",
                    "await_human",
                ],
            )),
        }
    }
}

/// Local plan/document binding declared on [`AwaitHumanDirective::binds`].
/// Accepts the finalized contract object `{"name": "draft", "sha256": "<64-hex>"}` as well as
/// legacy bare stage/bind strings (`"plan"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WaitBinds {
    Structured { name: String, sha256: String },
    Legacy(String),
}

impl WaitBinds {
    /// Binding key / stage name (`"draft"`, `"plan"`, etc.).
    pub fn name(&self) -> &str {
        match self {
            WaitBinds::Structured { name, .. } => name.as_str(),
            WaitBinds::Legacy(name) => name.as_str(),
        }
    }

    /// Expected lowercase 64-hex SHA-256 locked by the cell, when provided.
    pub fn expected_sha256(&self) -> Option<&str> {
        match self {
            WaitBinds::Structured { sha256, .. } => Some(sha256.as_str()),
            WaitBinds::Legacy(_) => None,
        }
    }

    /// True iff `name` is a valid wire id and any structured `sha256` is lowercase 64-hex.
    pub fn is_valid(&self) -> bool {
        let name = self.name();
        let name_ok = !name.is_empty()
            && name.len() <= limits::MAX_ID_CHARS
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'));
        name_ok && self.expected_sha256().is_none_or(is_valid_sha256_hex)
    }
}

/// Kind of answer a paused run waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HumanWaitKind {
    Question,
    PlanDecision,
    ActionApproval,
    Escalation,
}

/// One choice offered by an [`AwaitHumanDirective`]; `id` is what goes back in
/// [`RespondRequest::choice`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitOption {
    pub id: String,
    pub label: String,
    /// Engine 15: the Orchestrator may pick this option (`answered_by: auto`). Left out when
    /// false, and left out means only the person may pick it. Always a JSON boolean.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub orchestrator: bool,
    /// Picking this option approves what the wait asks about (tamma#892). Left out when false, and
    /// then it is no approval, whatever its id. It says nothing about who may pick it
    /// ([`Self::orchestrator`]). No option of a wait marked: see `PendingHuman::records_approval`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approves: bool,
}

/// The question or approval a paused run waits on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwaitHumanDirective {
    pub wait_id: String,
    pub step_seq: u32,
    pub stage_id: String,
    pub kind: HumanWaitKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    pub question: String,
    #[serde(default)]
    pub options: Vec<WaitOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumption_reason: Option<String>,
    /// When the wait ends without an answer; 0, or left out, means no deadline: only a person
    /// may answer it (see [`Self::has_no_timeout`]).
    #[serde(default)]
    pub expires_at_ms: u64,
    /// Questions to answer in one go (`desktop-requirements`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<WaitQuestion>,
    /// Optional local binding (`{"name", "sha256"}` or legacy `"plan"`) whose SHA-256 this
    /// approval binds to; if the bound local plan changes before execution, Desktop re-asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binds: Option<WaitBinds>,
    /// Engine 9: client-side question template (`{"fill": "..."}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_fill: Option<serde_json::Value>,
    /// Engine 9: local stage field supplying follow-up questions (`{"stage", "field", "dedupe"}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions_from: Option<serde_json::Value>,
    /// Engine 9: earlier stage ids whose local outputs this wait reads to fill its prompt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads_stages: Vec<String>,
    /// Engine 9: when `true`, the person's free-text answer stays local on the device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_stays_local: Option<bool>,
}

impl AwaitHumanDirective {
    /// True when the wait has no deadline: `expires_at_ms` is 0. Such a wait never expires and
    /// needs a person's answer, except an option marked [`WaitOption::orchestrator`].
    pub fn has_no_timeout(&self) -> bool {
        self.expires_at_ms == 0
    }
}

/// Who answered a paused run (audit only; the workflow treats both the same).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnsweredBy {
    Auto,
    User,
}

/// Pause state when resuming a suspended or interrupted run that has no `wait_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeState {
    Suspended,
    Interrupted,
}

/// `POST /v1/workflows/respond`: answers an `await_human` wait. The answer text goes only
/// here: `Debug` never prints it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RespondRequest {
    pub run_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    /// The person's note. On the wire it goes through [`crate::scrub`] like the issue text:
    /// pasted credentials and home folders (the computer's user name) never leave.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "scrub_answer"
    )]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<AnsweredBy>,
    /// Engine 9: closed reason code sent instead of `choice` when a wait could not be shown
    /// (e.g. `"missing_stage_output"` with `answered_by: "auto"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_state: Option<ResumeState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_request_id: Option<String>,
}

fn scrub_answer<S: serde::Serializer>(v: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(a) => s.serialize_some(&crate::scrub::scrub_clipped(a, limits::MAX_ANSWER_CHARS)),
        None => s.serialize_none(),
    }
}

impl std::fmt::Debug for RespondRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RespondRequest")
            .field("wait_id", &self.wait_id)
            .field("choice", &self.choice)
            .field("has_answer", &self.answer.is_some())
            .field("answered_by", &self.answered_by)
            .field("resume_state", &self.resume_state)
            .finish_non_exhaustive()
    }
}

/// One run or stage event recorded by the cell: ids and outcome codes only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEvent {
    pub seq: u32,
    pub at_ms: u64,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<AnsweredBy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

/// Run event kinds recorded by the cell.
pub mod event_kind {
    pub const RUN_STARTED: &str = "run.started";
    pub const STAGE_CHANGED: &str = "stage.changed";
    pub const ACTION_OUTCOME: &str = "action.outcome";
    pub const RUN_AWAITING_HUMAN: &str = "run.awaiting_human";
    pub const RUN_RESUMED: &str = "run.resumed";
    pub const RUN_HUMAN_WAIT_EXPIRED: &str = "run.human_wait_expired";
    pub const RUN_FINISHED: &str = "run.finished";
}

/// `POST /v1/workflows/events`: events with `seq > after_seq` of a run this seat owns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunEventsRequest {
    pub run_token: String,
    #[serde(default)]
    pub after_seq: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEventsResponse {
    pub protocol_version: String,
    pub run_id: String,
    pub workflow_version: String,
    pub events: Vec<RunEvent>,
}

/// Live state reported for an in-flight child sub-workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildRunState {
    Running,
    WaitingForPerson,
    /// Engine 11: child already reached a terminal state in a `for_each_flows` round.
    Ended,
}

/// One child's live state entry inside [`SpawnSubWorkflows`] or [`ActiveRun`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildState {
    pub child_run_id: String,
    pub state: ChildRunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnSubWorkflows {
    pub step_seq: u32,
    pub stage_id: String,
    pub await_all: bool,
    pub children: Vec<SubWorkflowSpawn>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_states: Vec<ChildState>,
    /// Engine 11: `for_each` repetition spec for child flows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_each: Option<ForEachSpec>,
    /// Engine 11: local-only summary/output shaping for child flows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<serde_json::Value>,
    /// Engine 11: when `true`, count local targets produced by this child flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count_targets: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubWorkflowSpawn {
    pub child_run_id: String,
    pub child_run_token: String,
    pub workflow_id: String,
    pub role: Role,
    pub depth: u8,
    pub directive: StepDirective,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<std::collections::BTreeMap<String, serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads_stages: Vec<String>,
    /// Engine 11: target identifier (`target-0..N`) for a `for_each_flows` child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// Engine 10: suggested follow-on workflow offered to the person when a run completes (never
/// started automatically by the client).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextFlowOffer {
    pub workflow_id: String,
    pub version: String,
}

impl NextFlowOffer {
    /// True iff `workflow_id` and `version` are bounded, valid wire tokens safe to persist and
    /// display to the person.
    pub fn is_valid(&self) -> bool {
        !self.workflow_id.is_empty()
            && self.workflow_id.len() <= limits::MAX_ID_CHARS
            && self
                .workflow_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
            && !self.version.is_empty()
            && self.version.len() <= 64
            && self.version.bytes().all(|b| b.is_ascii_graphic())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    pub steps_executed: u32,
    pub receipt_chain_hash: String,
    /// Terminal outcome (v2 runs: `succeeded` or `not_delivered`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<RunOutcome>,
    /// Engine 9: optional closed reason code on `not_delivered` (e.g. `"undo_failed"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    /// `desktop-requirements`: the document's digest (the document stays here).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<DocumentSummary>,
    /// `desktop-requirements`: written on stated assumptions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumed: Option<bool>,
    /// `desktop-requirements`: the workflow the client starts next, with the same context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_workflow_id: Option<String>,
    /// `desktop-requirements`: the stage the run completed at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
    /// `desktop-debug`: the fix's patch digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<DocumentSummary>,
    /// `desktop-debug`: the regression test's digest (absent without a reproduction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regression_test: Option<DocumentSummary>,
    /// `desktop-coding`: the run's result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding: Option<crate::devruns::CodingSummary>,
    /// Review findings this run deferred (a known issue or tech debt), filed or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Boxed: it would make every `Decision` as large as it is.
    pub deferral: Option<Box<Deferral>>,
    /// Review findings its child runs deferred, carried up at fan-in (follow-ups on the root).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_deferrals: Vec<Deferral>,
    /// Engine 10: suggested next workflow offered to the person (never auto-started).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_flow: Option<NextFlowOffer>,
}

impl RunSummary {
    /// The follow-up runs this (root) run handed out, one per issue.
    pub fn follow_ups(&self) -> Vec<FollowUp> {
        let mut out: Vec<FollowUp> = Vec::new();
        for f in self
            .deferral
            .as_deref()
            .into_iter()
            .chain(self.child_deferrals.iter())
            .filter(|d| d.filed)
            .filter_map(|d| d.follow_up.clone())
        {
            let expected = format!("{}.follow-up.{}", self.run_id, f.issue_number);
            if f.run_id == expected && !out.iter().any(|o| o.issue_number == f.issue_number) {
                out.push(f);
            }
        }
        out
    }
}

/// Explicit terminal outcome of a completed run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Succeeded,
    /// Verified, but every delivery action was denied: the change stays on the local branch.
    NotDelivered,
    Escalated,
    Halted,
    WaitExpired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EscalationDirective {
    pub stage_id: String,
    pub reason_code: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HaltCode {
    StepBudgetExhausted,
    RunExpired,
    PolicyViolation,
    /// v2: a human wait or a client suspension ran past its window.
    WaitExpired,
    /// v2: the seat cancelled the run (`POST /v1/workflows/cancel`).
    Cancelled,
}

impl HaltCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            HaltCode::StepBudgetExhausted => "step_budget_exhausted",
            HaltCode::RunExpired => "run_expired",
            HaltCode::PolicyViolation => "policy_violation",
            HaltCode::WaitExpired => "wait_expired",
            HaltCode::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HaltReason {
    pub code: HaltCode,
    pub message: String,
}

/// `POST /v1/workflows/active`: the seat's unfinished root runs; the filters only narrow it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveRunsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

/// What an unfinished run waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingFor {
    Human,
    Step,
    Children,
}

/// The open wait of a run waiting for a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveWait {
    pub wait_id: String,
    pub stage_id: String,
    pub kind: HumanWaitKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    pub question: String,
    #[serde(default)]
    pub options: Vec<WaitOption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<WaitQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumption_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
}

/// One unfinished run. It carries no token: continue with the one kept for `run_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveRun {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elsa_instance_id: Option<String>,
    pub workflow_id: String,
    #[serde(default)]
    pub workflow_version: String,
    pub stage_id: String,
    #[serde(default)]
    pub stage_label: String,
    pub waiting_for: WaitingFor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<ActiveWait>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<ActiveRun>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_instance_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_states: Vec<ChildState>,
    #[serde(default)]
    pub round: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmark_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_context: Option<RunContext>,
    #[serde(default)]
    pub started_at_ms: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveRunsResponse {
    pub protocol_version: String,
    pub runs: Vec<ActiveRun>,
}

/// `POST /v1/workflows/cancel`: answers `halt` with code `cancelled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRunRequest {
    pub run_token: String,
}

// ---------------------------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvaluateKind {
    Ambiguity,
    PlanCritique,
    Gate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutonomyLevel {
    Supervised,
    Guided,
    Autonomous,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluateRequest {
    pub run_token: String,
    pub kind: EvaluateKind,
    pub autonomy: AutonomyLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<IssueContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<StepReceipt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateVerdict {
    Pass,
    Revise,
    Escalate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvaluateResponse {
    pub protocol_version: String,
    pub kind: EvaluateKind,
    pub verdict: GateVerdict,
    pub score: f32,
    pub proceed_autonomously: bool,
    pub findings: Vec<Finding>,
}

// ---------------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    Unauthorized,
    Forbidden,
    NotFound,
    /// Retention-pruned or missing workflow instance on the Brain cell (HTTP 404).
    UnknownInstance,
    InvalidRunToken,
    RunTokenExpired,
    ReplayDetected,
    StaleStep,
    Conflict,
    /// `cancel` of a run that already finished.
    InstanceFinished,
    /// `cancel` of a child run (only roots are cancelled).
    NotARoot,
    /// Cell 409: child outcome disagreed with parent expectation (`tamma-brain` #85).
    ChildOutcomeMismatch,
    /// Cell 409: bookmark or state moved before reply (`tamma-brain` #85).
    StaleBookmark,
    /// Cell 400: start request omitted one or more declared flow inputs (`tamma#800`).
    MissingInputs,
    /// Cell 400: start request supplied invalid flow input values (`tamma#800`).
    InvalidInputs,
    /// Cell 400: start request supplied undeclared flow inputs (`tamma#800`).
    UnexpectedInputs,
    /// Cell 400: malformed `StepReceipt.report` (`tamma#800`).
    InvalidReport,
    /// Cell 400: `StepReceipt.report` sent when undeclared (`tamma#800`).
    UnexpectedReport,
    /// Cell 400: malformed `StepReceipt.hashes` (`tamma#800`).
    InvalidHashes,
    /// Cell 400: `StepReceipt.hashes` sent when undeclared (`tamma#800`).
    UnexpectedHashes,
    /// Cell 400: `StepReceipt.calls` sent when undeclared (`tamma#803`).
    UnexpectedCalls,
    /// Cell 400: malformed `StepReceipt.calls` (`tamma#803`).
    InvalidCalls,
    /// Cell 400: malformed receipt/respond `reason_code` (`tamma#803`).
    InvalidReasonCode,
    /// Cell 400: unexpected receipt/respond `reason_code` (`tamma#803`).
    UnexpectedReasonCode,
    /// Cell 400: `StepReceipt.votes` sent on a non-seat step (`tamma#805`).
    UnexpectedVotes,
    /// Cell 400: malformed `StepReceipt.votes` (`tamma#805`).
    InvalidVotes,
    /// Cell 400: `StepReceipt.targets` sent when undeclared (`tamma#806`).
    UnexpectedTargets,
    /// Cell 400: malformed `StepReceipt.targets` (`tamma#806`).
    InvalidTargets,
    /// Cell 400: `items` sent on a step without `for_each` (`tamma#799`).
    UnexpectedItems,
    /// Cell 400: malformed `for_each` `items` list (`tamma#799`).
    InvalidItems,
    /// Cell 409: run is awaiting child sub-workflows (`tamma-brain#85`).
    AwaitingChildren,
    /// Cell 409: run is awaiting human response (`tamma-brain#85`).
    AwaitingHuman,
    /// Cell 409: bookmark already claimed (`tamma-brain#85`).
    BookmarkClaimed,
    /// Cell 409: child workflow has not finished yet (`tamma-brain#85`).
    ChildNotFinished,
    /// Cell 409: fan-in receipt disagreed with active children (`tamma-brain#85`).
    FanInMismatch,
    /// Cell 409: instance state not yet ready (`tamma-brain#85`).
    InstanceStateNotReady,
    /// Cell 409: flow requires a newer cell image (`tamma-brain#85`).
    NeedsNewerCell,
    /// Cell 409: no pending step on instance (`tamma-brain#85`).
    NoPendingStep,
    /// Cell 409: respond sent when instance is not awaiting human (`tamma-brain#85`).
    NotAwaitingHuman,
    /// Cell 409: instance is not in a resumable state (`tamma-brain#85`).
    NotResumable,
    /// Cell 409: run id already exists with conflicting request (`tamma-brain#85`).
    RunIdConflict,
    /// Cell 409: receipt stage id disagreed with pending stage (`tamma-brain#85`).
    StageMismatch,
    /// Cell 409: respond wait id disagreed with active wait (`tamma-brain#85`).
    WaitIdMismatch,
    /// Cell 422: client lacks a required flow capability (`tamma#799`).
    ClientUpdateRequired,
    PayloadTooLarge,
    RateLimited,
    Internal,
    Unavailable,
    #[serde(rename = "PROTOCOL.UPDATE_REQUIRED")]
    ProtocolUpdateRequired,
    #[serde(rename = "ENTITLEMENT.TAMMA_AI_REQUIRED")]
    EntitlementTammaAiRequired,
    #[serde(rename = "WORKFLOW.VERSION_RETIRED")]
    WorkflowVersionRetired,
    #[serde(rename = "WORKFLOW.NOT_AVAILABLE")]
    WorkflowNotAvailable,
    #[serde(rename = "CELL.POOL_MISMATCH")]
    CellPoolMismatch,
    #[serde(rename = "CELL.UNAVAILABLE")]
    CellUnavailable,
    #[serde(rename = "CELL.UPSTREAM_ERROR")]
    CellUpstreamError,
    #[serde(rename = "CELL.UNKNOWN_CALL_TYPE")]
    CellUnknownCallType,
}

impl ErrorCode {
    /// Exact wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCode::BadRequest => "bad_request",
            ErrorCode::Unauthorized => "unauthorized",
            ErrorCode::Forbidden => "forbidden",
            ErrorCode::NotFound => "not_found",
            ErrorCode::UnknownInstance => "unknown_instance",
            ErrorCode::InvalidRunToken => "invalid_run_token",
            ErrorCode::RunTokenExpired => "run_token_expired",
            ErrorCode::ReplayDetected => "replay_detected",
            ErrorCode::StaleStep => "stale_step",
            ErrorCode::Conflict => "conflict",
            ErrorCode::InstanceFinished => "instance_finished",
            ErrorCode::NotARoot => "not_a_root",
            ErrorCode::ChildOutcomeMismatch => "child_outcome_mismatch",
            ErrorCode::StaleBookmark => "stale_bookmark",
            ErrorCode::MissingInputs => "missing_inputs",
            ErrorCode::InvalidInputs => "invalid_inputs",
            ErrorCode::UnexpectedInputs => "unexpected_inputs",
            ErrorCode::InvalidReport => "invalid_report",
            ErrorCode::UnexpectedReport => "unexpected_report",
            ErrorCode::InvalidHashes => "invalid_hashes",
            ErrorCode::UnexpectedHashes => "unexpected_hashes",
            ErrorCode::UnexpectedCalls => "unexpected_calls",
            ErrorCode::InvalidCalls => "invalid_calls",
            ErrorCode::InvalidReasonCode => "invalid_reason_code",
            ErrorCode::UnexpectedReasonCode => "unexpected_reason_code",
            ErrorCode::UnexpectedVotes => "unexpected_votes",
            ErrorCode::InvalidVotes => "invalid_votes",
            ErrorCode::UnexpectedTargets => "unexpected_targets",
            ErrorCode::InvalidTargets => "invalid_targets",
            ErrorCode::UnexpectedItems => "unexpected_items",
            ErrorCode::InvalidItems => "invalid_items",
            ErrorCode::AwaitingChildren => "awaiting_children",
            ErrorCode::AwaitingHuman => "awaiting_human",
            ErrorCode::BookmarkClaimed => "bookmark_claimed",
            ErrorCode::ChildNotFinished => "child_not_finished",
            ErrorCode::FanInMismatch => "fan_in_mismatch",
            ErrorCode::InstanceStateNotReady => "instance_state_not_ready",
            ErrorCode::NeedsNewerCell => "needs_newer_cell",
            ErrorCode::NoPendingStep => "no_pending_step",
            ErrorCode::NotAwaitingHuman => "not_awaiting_human",
            ErrorCode::NotResumable => "not_resumable",
            ErrorCode::RunIdConflict => "run_id_conflict",
            ErrorCode::StageMismatch => "stage_mismatch",
            ErrorCode::WaitIdMismatch => "wait_id_mismatch",
            ErrorCode::ClientUpdateRequired => "client_update_required",
            ErrorCode::PayloadTooLarge => "payload_too_large",
            ErrorCode::RateLimited => "rate_limited",
            ErrorCode::Internal => "internal",
            ErrorCode::Unavailable => "unavailable",
            ErrorCode::ProtocolUpdateRequired => "PROTOCOL.UPDATE_REQUIRED",
            ErrorCode::EntitlementTammaAiRequired => "ENTITLEMENT.TAMMA_AI_REQUIRED",
            ErrorCode::WorkflowVersionRetired => "WORKFLOW.VERSION_RETIRED",
            ErrorCode::WorkflowNotAvailable => "WORKFLOW.NOT_AVAILABLE",
            ErrorCode::CellPoolMismatch => "CELL.POOL_MISMATCH",
            ErrorCode::CellUnavailable => "CELL.UNAVAILABLE",
            ErrorCode::CellUpstreamError => "CELL.UPSTREAM_ERROR",
            ErrorCode::CellUnknownCallType => "CELL.UNKNOWN_CALL_TYPE",
        }
    }

    /// Daemon-facing stable code: dotted server codes verbatim, the rest as `BRAIN.<UPPER>`.
    pub fn stable(self) -> String {
        let wire = self.as_str();
        if wire.contains('.') {
            wire.to_owned()
        } else {
            format!("BRAIN.{}", wire.to_ascii_uppercase())
        }
    }
}

/// Error envelope returned with every non-2xx response (`BrainError` server-side).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[cfg(test)]
mod hygiene_receipt_tests {
    use super::*;
    use serde_json::json;

    fn good() -> serde_json::Value {
        json!({"workflow_id": "git-commit-push", "run_id": format!("wf-{}", uuid::Uuid::now_v7()),
               "step_id": "hygiene-check", "outcome": "secret-staged",
               "counts": {"secret": 1, "generated": 0, "local": 2}, "rules_added": 0, "files_untracked": 0})
    }

    #[test]
    fn only_the_contract_shape_and_strings_are_accepted() {
        let r = HygieneReceipt::from_value(good()).unwrap();
        assert_eq!(serde_json::to_value(&r).unwrap(), good_with(&r.run_id));
        // Any extra field (a path, a message, a digest) is refused.
        for extra in ["path", "paths", "message", "digest", "glob"] {
            let mut v = good();
            v[extra] = json!("CANARY_HYG_7Q.env");
            assert!(HygieneReceipt::from_value(v).is_none(), "{extra}");
        }
        let mut v = good();
        v["counts"]["names"] = json!(["x"]);
        assert!(HygieneReceipt::from_value(v).is_none());
        // Only the contract's strings, for the right step and workflow.
        for (k, bad) in [
            ("outcome", "CANARY_HYG_7Q.env"),
            ("outcome", "pushed"),
            ("step_id", "scan"),
            ("workflow_id", "other"),
            ("run_id", "CANARY_HYG_7Q.env"),
            ("run_id", "wf-00000000-0000-4000-8000-000000000000"),
        ] {
            let mut v = good();
            v[k] = json!(bad);
            assert!(HygieneReceipt::from_value(v).is_none(), "{k}={bad}");
        }
    }

    fn good_with(run_id: &str) -> serde_json::Value {
        let mut v = good();
        v["run_id"] = json!(run_id);
        v
    }

    #[test]
    fn the_outcomes_are_receipt_reasons() {
        for (_, _, outcomes) in HYGIENE_STEPS {
            for o in *outcomes {
                assert_eq!(receipt_reason(o), Some(*o));
            }
        }
        for o in HYGIENE_RUN_OUTCOMES {
            assert_eq!(receipt_reason(o), Some(*o));
        }
        assert_eq!(receipt_reason("CANARY_HYG_7Q.env"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A Lite push in a project with no git remote reports `git_action.no_remote`: the code is
    /// on the allowlist, so the Brain receives it (an unknown code drops every note).
    #[test]
    fn the_no_remote_code_is_a_receipt_reason_and_reaches_the_brain() {
        assert_eq!(
            receipt_reason("git_action.no_remote"),
            Some("git_action.no_remote")
        );
        assert_eq!(
            receipt_reason("git_action.merged_locally_no_pr"),
            Some("git_action.merged_locally_no_pr")
        );
        assert_eq!(
            receipt_reason("git_action.local_branch_ready"),
            Some("git_action.local_branch_ready")
        );
        assert_eq!(receipt_reason("git_action.no_remote_x"), None);
        let receipt = crate::driver::build_receipt(vec![crate::driver::CallOutcome::blocked(
            "git_action.no_remote",
        )]);
        let v = serde_json::to_value(&receipt).unwrap();
        assert_eq!(v["notes"], "git_action.no_remote", "{v}");
    }

    /// A `commit` stage with nothing to commit, or whose last commit is gone, says so with a
    /// code of its own.
    #[test]
    fn a_commit_stages_own_codes_reach_the_brain_without_an_outcome() {
        for code in ["git_action.nothing_to_commit", "git_action.commit_lost"] {
            let failed = crate::driver::CallOutcome::failed(code);
            let v = serde_json::to_value(crate::driver::build_receipt(vec![failed])).unwrap();
            assert_eq!(v["notes"], code, "{v}");
            assert_eq!(v["status"], "failed", "{v}");
            assert!(v.get("action_outcome").is_none(), "{v}");
        }
    }

    /// A delivery whose done checks fail on the commit reports `git_action.premerge_failed`.
    #[test]
    fn the_premerge_failed_code_is_a_receipt_reason_and_reaches_the_brain() {
        let receipt = crate::driver::build_receipt(vec![crate::driver::CallOutcome::failed(
            "git_action.premerge_failed",
        )]);
        let v = serde_json::to_value(&receipt).unwrap();
        assert_eq!(v["notes"], "git_action.premerge_failed", "{v}");
    }

    /// A refused edit of the project's own tests reaches the server as its closed code, never
    /// the files or what changed in them (#1172, #1176).
    #[test]
    fn the_refused_test_edit_codes_reach_the_brain_without_their_detail() {
        for (code, status) in [
            (
                "existing_tests_edited",
                crate::driver::CallStatus::NeedsRevision,
            ),
            ("no_base_commit", crate::driver::CallStatus::Blocked),
        ] {
            let receipt = crate::driver::build_receipt(vec![crate::driver::CallOutcome {
                status,
                note: Some(code.into()),
                local_detail: Some("`test/canary.test.js` (deleted)".into()),
                ..Default::default()
            }]);
            let v = serde_json::to_value(&receipt).unwrap();
            assert_eq!(v["notes"], code, "{v}");
            assert!(!v.to_string().contains("canary"), "{v}");
        }
    }

    #[test]
    fn evaluation_omits_free_text_from_receipt_metadata() {
        let marker = "synthetic-provider-output";
        let req: EvaluateRequest = serde_json::from_value(json!({
            "run_token": "test-token", "kind": "gate", "autonomy": "guided",
            "issue": {"title":"request", "language":marker},
            "receipt": {"status":"blocked", "notes":marker, "documents":[
                {"kind":"plan","sha256":"a".repeat(64),"byte_len":20,"summary":marker}
            ]}
        }))
        .unwrap();
        let body = serde_json::to_value(req).unwrap();
        assert!(!body.to_string().contains(marker));
        assert!(body["issue"].get("language").is_none());
        assert!(body["receipt"].get("notes").is_none());
        assert!(body["receipt"]["documents"][0].get("summary").is_none());
    }

    #[test]
    fn error_codes_round_trip_their_wire_spelling() {
        for code in [
            ErrorCode::EntitlementTammaAiRequired,
            ErrorCode::WorkflowVersionRetired,
            ErrorCode::WorkflowNotAvailable,
            ErrorCode::CellPoolMismatch,
            ErrorCode::CellUnavailable,
            ErrorCode::CellUpstreamError,
            ErrorCode::Unauthorized,
            ErrorCode::RateLimited,
        ] {
            let v = serde_json::to_value(code).unwrap();
            assert_eq!(v, json!(code.as_str()));
        }
        assert_eq!(ErrorCode::Unauthorized.stable(), "BRAIN.UNAUTHORIZED");
        assert_eq!(
            ErrorCode::CellUnavailable.stable(),
            "CELL.UNAVAILABLE".to_owned()
        );
    }

    #[test]
    fn start_requests_reject_custom_workflow_fields() {
        let ok: Result<StartRunRequest, _> = serde_json::from_value(json!({
            "workflow_id": "feature.v1", "issue": {"title": "t"}
        }));
        assert!(ok.is_ok());
        for extra in ["definition", "graph", "steps", "yaml"] {
            let mut v = json!({"workflow_id": "feature.v1", "issue": {"title": "t"}});
            v[extra] = json!({"nodes": []});
            let r: Result<StartRunRequest, _> = serde_json::from_value(v);
            assert!(r.is_err(), "{extra} must be rejected");
        }
    }

    #[test]
    fn decisions_use_the_tagged_kind_body_shape() {
        let d = Decision::Halt(HaltReason {
            code: HaltCode::RunExpired,
            message: "m".into(),
        });
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v["kind"], "halt");
        assert_eq!(v["body"]["code"], "run_expired");
        let call: ExactCall = serde_json::from_value(json!({
            "type": "git_action", "action_key": "commit"
        }))
        .unwrap_or(ExactCall::GitAction {
            action_key: String::new(),
            base_ref: None,
            allow_detached: None,
        });
        assert_eq!(call.kind(), "git_action");
    }

    #[test]
    fn v2_shapes_match_the_brain_contract() {
        let d: Decision = serde_json::from_value(json!({"kind": "await_human", "body": {
            "wait_id": "w1", "step_seq": 4, "stage_id": "push", "kind": "action_approval",
            "question": "Push?", "options": [{"id": "approve", "label": "Approve"}],
            "action_key": "push", "expires_at_ms": 9
        }}))
        .unwrap();
        let Decision::AwaitHuman(w) = d else {
            panic!("await_human");
        };
        assert_eq!(w.kind, HumanWaitKind::ActionApproval);
        let halt: Decision = serde_json::from_value(
            json!({"kind": "halt", "body": {"code": "wait_expired", "message": "m"}}),
        )
        .unwrap();
        assert!(matches!(
            halt,
            Decision::Halt(HaltReason {
                code: HaltCode::WaitExpired,
                ..
            })
        ));
        let done: Decision = serde_json::from_value(json!({"kind": "complete", "body": {
            "run_id": "r", "steps_executed": 3, "receipt_chain_hash": "h", "outcome": "not_delivered"
        }}))
        .unwrap();
        assert!(matches!(
            done,
            Decision::Complete(RunSummary {
                outcome: Some(RunOutcome::NotDelivered),
                ..
            })
        ));

        // Only delivery action keys leave the machine.
        let mut receipt: StepReceipt =
            serde_json::from_value(json!({"status": "succeeded"})).unwrap();
        receipt.action_outcome = Some(ActionOutcome::NeedsApproval);
        receipt.action_key = Some("open_pull_request".into());
        let v = serde_json::to_value(&receipt).unwrap();
        assert_eq!(v["action_outcome"], "needs_approval");
        assert_eq!(v["action_key"], "open_pull_request");
        receipt.action_key = Some("/home/alice/repo".into());
        let v = serde_json::to_value(&receipt).unwrap();
        assert!(v.get("action_key").is_none());

        let req = RespondRequest {
            run_token: "t".into(),
            wait_id: Some("w1".into()),
            choice: Some("approve".into()),
            answer: Some("ANSWER-MARKER".into()),
            answered_by: Some(AnsweredBy::User),
            reason_code: None,
            resume_state: None,
            client_request_id: None,
        };
        assert!(!format!("{req:?}").contains("ANSWER-MARKER"));
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["answered_by"], "user");
        assert!(v.get("resume_state").is_none());

        // The answer is scrubbed and clipped on the wire: a home folder keeps `~` only, a
        // pasted key is redacted.
        let key = ["sk", "ant", "api03"].join("-") + "-Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9";
        let req = RespondRequest {
            answer: Some(format!(
                "see /home/answerprobe/acme/notes.md and use {key} {}",
                "x".repeat(limits::MAX_ANSWER_CHARS)
            )),
            ..req
        };
        let sent = serde_json::to_value(&req).unwrap()["answer"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!sent.contains("answerprobe"), "{sent}");
        assert!(!sent.contains("Zq9Zq9"), "{sent}");
        assert!(sent.contains("~/") && sent.contains("[REDACTED]"), "{sent}");
        assert!(sent.chars().count() <= limits::MAX_ANSWER_CHARS);
    }

    #[test]
    fn directive_debug_never_prints_the_brief() {
        let d = StepDirective {
            step_id: "s".into(),
            step_seq: 1,
            stage_id: "plan".into(),
            pack_version: "p@1".into(),
            workflow_version: "1".into(),
            role: Role::Planner,
            recommended_tier: ModelTier::Fast,
            compiled_brief: "BRIEF-MARKER".into(),
            acceptance_checks: vec!["CHECK-MARKER".into()],
            exact_calls: vec![],
            max_retries: 0,
            directive_hash: "h".into(),
            expires_at_ms: 0,
            watermark_id: "WM-MARKER".into(),
            review_vote: None,
            output_schema: None,
            labels: Vec::new(),
            step_kind: None,
            narration: None,
            timeout_ms: None,
            poll_interval_ms: None,
            retry_policy: None,
            approval_policy: None,
            reads_stages: Vec::new(),
            output: None,
            hash: None,
            for_each: None,
            brief_fill: None,
            after_calls: None,
            seats: Vec::new(),
            pass: None,
            count_targets: None,
            accepts_action_outcomes: Vec::new(),
            prompt: None,
        };
        let shown = format!("{d:?}");
        assert!(!shown.contains("MARKER"), "{shown}");
    }

    /// The list never makes a step fail to parse, and only a known name in it counts.
    #[test]
    fn a_step_names_the_extra_action_outcomes_its_cell_takes() {
        let step = |accepts: Option<serde_json::Value>| -> StepDirective {
            let mut d = json!({
                "step_id": "s", "step_seq": 1, "stage_id": "save_it", "pack_version": "p@1",
                "workflow_version": "1", "role": "orchestrator", "compiled_brief": "",
                "acceptance_checks": [], "max_retries": 0, "directive_hash": "h",
                "expires_at_ms": 0, "watermark_id": "w",
            });
            if let Some(names) = accepts {
                d["accepts_action_outcomes"] = names;
            }
            serde_json::from_value(d).unwrap()
        };
        for (names, accepted) in [
            (None, false),
            (Some(json!([])), false),
            (Some(json!(["made_up_later"])), false),
            (Some(json!(["nothing_to_do"])), true),
            (Some(json!(["made_up_later", "nothing_to_do"])), true),
        ] {
            let d = step(names.clone());
            assert_eq!(
                d.accepts_action_outcome(ActionOutcome::NothingToDo),
                accepted,
                "{names:?}"
            );
            // Left out again when empty; an unknown name is kept as it came.
            let sent = serde_json::to_value(&d).unwrap();
            assert_eq!(
                sent.get("accepts_action_outcomes").cloned(),
                names.filter(|n| n != &json!([]))
            );
        }
    }

    #[test]
    fn the_flows_declaration_says_what_is_a_review_not_the_roles_name() {
        let step = |fields: serde_json::Value| -> StepDirective {
            let mut d = json!({
                "step_id": "s", "step_seq": 1, "stage_id": "look", "pack_version": "p@1",
                "workflow_version": "1", "role": "reviewer", "recommended_tier": "fast",
                "compiled_brief": "", "acceptance_checks": [], "exact_calls": [],
                "max_retries": 0, "directive_hash": "h", "expires_at_ms": 0,
                "watermark_id": "w",
            });
            for (k, v) in fields.as_object().unwrap() {
                d[k] = v.clone();
            }
            serde_json::from_value(d).unwrap()
        };
        let report = json!({"report": {"fit": {"enum": ["fits", "strays"]}}});
        // Declared a review: one for every role, also with a report beside it.
        for fields in [
            json!({"review_vote": true}),
            json!({"review_vote": true, "output": report}),
            json!({"output_schema": "review_vote"}),
            json!({"output_schema": "review_findings", "output": report}),
            json!({"seats": ["tester", "pentester"]}),
            json!({"output": {"report": {
                "round": {"enum": ["approved", "progress", "stuck"]}}}}),
        ] {
            let d = step(fields.clone());
            assert!(d.is_review_operation(Role::Reviewer), "{fields}");
            assert!(d.is_review_operation(Role::Tester), "{fields}");
        }
        // Declares another answer: a report for every role.
        for fields in [
            json!({"output": report}),
            json!({"output_schema": "made_up_list"}),
        ] {
            let d = step(fields.clone());
            assert!(d.declares_report(), "{fields}");
            assert!(!d.is_review_operation(Role::Reviewer), "{fields}");
            assert!(!d.is_review_operation(Role::Tester), "{fields}");
        }
        // Declares nothing about its answer: the role decides, as before.
        for fields in [
            json!({}),
            json!({"review_vote": false}),
            json!({"output": {"local": {"text": {"max_chars": 10}}}}),
            // An empty or malformed report declares none.
            json!({"output": {"report": {}}}),
            json!({"output": {"report": null}}),
            json!({"output": {"report": "yes"}}),
            json!({"output": {"report": ["fit"]}}),
            json!({"output": {"report": {"fit": {"enum": []}}}}),
        ] {
            let d = step(fields.clone());
            assert!(!d.declares_report(), "{fields}");
            assert!(d.is_review_operation(Role::Reviewer), "{fields}");
            assert!(!d.is_review_operation(Role::Tester), "{fields}");
        }
    }

    #[test]
    fn unknown_instance_parses_and_marks_run_missing() {
        let code: ErrorCode = serde_json::from_value(json!("unknown_instance")).unwrap();
        assert_eq!(code, ErrorCode::UnknownInstance);
        assert_eq!(code.stable(), "BRAIN.UNKNOWN_INSTANCE");
        let err = crate::error::BrainClientError::Api {
            status: 404,
            code: Some(code),
            message: "pruned past retention".into(),
            retry_after_ms: None,
        };
        assert!(err.is_run_missing());
        assert_eq!(err.code(), Some(ErrorCode::UnknownInstance));
    }

    #[test]
    fn review_issues_round_trip_and_are_left_out_when_absent() {
        let raw = serde_json::json!({
            "status": "succeeded",
            "review_approved": false,
            "tests_passed": true,
            "review_issues": [
                {"id": "nan-sort", "severity": "major", "category": "edge_case"},
                {"id": "ac2", "severity": "blocking", "category": "acceptance"},
            ],
        });
        let r: StepReceipt = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(r.review_issues.as_ref().map(Vec::len), Some(2));
        assert_eq!(serde_json::to_value(&r).unwrap(), raw);

        // Without findings the field is left out, as older cells expect.
        let none = StepReceipt {
            review_issues: None,
            ..r
        };
        assert!(serde_json::to_value(&none)
            .unwrap()
            .get("review_issues")
            .is_none());
    }

    /// The call exactly as the cell sends it (wiki/desktop/File-Issue-Directive.md).
    fn spec_call() -> serde_json::Value {
        json!({
            "type": "file_issue",
            "kind": "tech-debt",
            "title": "Tech debt: self-review findings sum_order in \"Add CSV export\"",
            "body": "## Findings\n- `sum_order` (minor, plan)\n",
            "labels": ["tech-debt", "tamma:p2"],
            "doc_location_hint": "project_conventions",
            "code_comment": { "prefix": "TECH-DEBT", "sites": [] },
            "when": "fix_next",
            "finding_ids": ["sum_order"]
        })
    }

    #[test]
    fn the_file_issue_call_reads_exactly_and_refuses_unknown_fields() {
        let call: ExactCall = serde_json::from_value(spec_call()).unwrap();
        let ExactCall::FileIssue(f) = &call else {
            panic!("{call:?}")
        };
        assert!(f.is_valid());
        assert_eq!(call.kind(), "file_issue");
        assert_eq!(serde_json::to_value(&call).unwrap(), spec_call());
        let mut extra = spec_call();
        extra["assignee"] = json!("someone");
        assert!(serde_json::from_value::<ExactCall>(extra).is_err());
        let mut extra = spec_call();
        extra["code_comment"]["template"] = json!("x");
        assert!(serde_json::from_value::<ExactCall>(extra).is_err());
        // Values outside the closed sets are never filed.
        for (field, bad) in [
            ("kind", json!("bug")),
            ("when", json!("someday")),
            ("labels", json!(["tech-debt", "urgent"])),
            ("labels", json!(["known-issue", "tamma:p2"])),
            ("title", json!("")),
            ("title", json!("a\nb")),
        ] {
            let mut v = spec_call();
            v[field] = bad;
            let ExactCall::FileIssue(f) = serde_json::from_value::<ExactCall>(v).unwrap() else {
                unreachable!()
            };
            assert!(!f.is_valid(), "{field}");
        }
        let mut v = spec_call();
        v["code_comment"]["prefix"] = json!("KNOWN ISSUE");
        let ExactCall::FileIssue(f) = serde_json::from_value::<ExactCall>(v).unwrap() else {
            unreachable!()
        };
        assert!(!f.is_valid());
    }

    #[test]
    fn a_v2_start_declares_file_issue_and_a_v1_start_does_not() {
        assert_eq!(
            capabilities_for(Some(PROTOCOL_VERSION_V2)),
            Some(vec![
                "file_issue".to_owned(),
                CAPABILITY_OPTIONAL_MAX_TURNS.to_owned(),
                CAPABILITY_READS_STAGES.to_owned(),
                CAPABILITY_FOR_EACH.to_owned(),
                CAPABILITY_CALLS_AND_FILL.to_owned(),
                CAPABILITY_SEATS.to_owned(),
                CAPABILITY_STAGE_PROMPTS.to_owned(),
            ])
        );
        assert_eq!(capabilities_for(Some("v1")), None);
        assert_eq!(capabilities_for(None), None);
        let req = crate::devruns::start_request(
            crate::devruns::DESKTOP_CODING_WORKFLOW_ID,
            RunContext {
                device_id: "d".into(),
                thread_id: "t".into(),
                project_id: None,
                request_id: None,
                origin: RunOrigin::Chat,
            },
            &[],
            "r1",
        );
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(
            v["capabilities"],
            json!(["file_issue", "optional_max_turns", "reads_stages"])
        );
        assert!(v.get("follow_up_of").is_none());
    }

    #[test]
    fn a_filed_issue_must_have_a_number_a_known_place_and_a_web_url() {
        let ok = FiledIssue {
            number: 812,
            url: Some("https://github.com/acme/app/issues/812".into()),
            reused: false,
            doc_location: "dev_bugs".into(),
        };
        assert!(ok.is_valid());
        assert!(FiledIssue {
            url: None,
            ..ok.clone()
        }
        .is_valid());
        assert!(!FiledIssue {
            number: 0,
            ..ok.clone()
        }
        .is_valid());
        assert!(!FiledIssue {
            doc_location: "elsewhere".into(),
            ..ok.clone()
        }
        .is_valid());
        assert!(!FiledIssue {
            url: Some("javascript:alert(1)".into()),
            ..ok.clone()
        }
        .is_valid());
        let receipt = StepReceipt {
            action_outcome: Some(ActionOutcome::Done),
            filed_issue: Some(ok),
            ..crate::driver::build_receipt(vec![])
        };
        let v = serde_json::to_value(&receipt).unwrap();
        assert_eq!(v["action_outcome"], "done");
        assert_eq!(
            v["filed_issue"],
            json!({"number": 812, "url": "https://github.com/acme/app/issues/812", "reused": false, "doc_location": "dev_bugs"})
        );
        assert_eq!(receipt_reason("unsupported"), Some("unsupported"));
    }

    #[test]
    fn a_root_hands_out_one_follow_up_per_issue_with_its_own_run_id() {
        let summary: RunSummary = serde_json::from_value(json!({
            "run_id": "run-123", "steps_executed": 9, "receipt_chain_hash": "c",
            "deferral": {"kind": "tech_debt", "when": "fix_next", "by": "orchestrator",
                "priority": "p2", "finding_ids": ["sum_order"], "filed": true, "issue_number": 812,
                "issue_url": "https://github.com/acme/app/issues/812", "doc_location": "dev_bugs",
                "summary": "Deferred as tech debt #812 (fix queued next).",
                "follow_up": {"issue_number": 812, "when": "after_delivery", "run_id": "run-123.follow-up.812"}},
            "child_deferrals": [
                {"kind": "known_issue", "when": "fix_next", "by": "person", "finding_ids": ["a"],
                 "filed": true, "issue_number": 812, "doc_location": "none", "summary": "s",
                 "follow_up": {"issue_number": 812, "when": "after_delivery", "run_id": "run-123.follow-up.812"}},
                {"kind": "known_issue", "when": "fix_next", "by": "person", "finding_ids": ["b"],
                 "filed": true, "issue_number": 9, "doc_location": "none", "summary": "s",
                 "follow_up": {"issue_number": 9, "when": "after_delivery", "run_id": "other.follow-up.9"}},
                {"kind": "tech_debt", "when": "backlog", "by": "person", "finding_ids": ["c"],
                 "filed": false, "not_filed_reason": "skipped", "summary": "Deferred as tech debt, not filed (skipped)."}
            ]
        }))
        .unwrap();
        let f = summary.follow_ups();
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].run_id, "run-123.follow-up.812");
        assert_eq!(
            summary.child_deferrals[2].not_filed_reason.as_deref(),
            Some("skipped")
        );
    }

    #[test]
    fn a_follow_up_starts_only_with_the_run_id_its_parent_handed_out() {
        let mut req = crate::devruns::start_request(
            crate::devruns::DESKTOP_CODING_WORKFLOW_ID,
            RunContext {
                device_id: "d".into(),
                thread_id: "t".into(),
                project_id: None,
                request_id: None,
                origin: RunOrigin::Issue,
            },
            &[],
            "run-123.follow-up.812",
        );
        req.follow_up_of = Some(FollowUpOf {
            run_id: "run-123".into(),
            issue_number: 812,
        });
        crate::client::validate_start(&req).unwrap();
        req.client_request_id = Some("run-123.follow-up.9".into());
        assert!(crate::client::validate_start(&req).is_err());
    }

    #[test]
    fn provider_turn_max_turns_is_optional_on_the_wire() {
        // Missing `max_turns` deserializes as `None` (no limit) and stays omitted on serialize.
        let without: ExactCall = serde_json::from_value(json!({
            "type": "provider_turn",
            "role": "planner",
            "tier": "frontier",
            "allowed_tools": ["read", "grep", "glob"],
        }))
        .unwrap();
        assert_eq!(
            without,
            ExactCall::ProviderTurn {
                role: Role::Planner,
                tier: ModelTier::Frontier,
                allowed_tools: vec!["read".into(), "grep".into(), "glob".into()],
                max_turns: None,
                timeout_ms: None,
                skill: None,
            }
        );
        let wire = serde_json::to_value(&without).unwrap();
        assert!(wire.get("max_turns").is_none(), "{wire}");
        assert!(wire.get("skill").is_none(), "{wire}");

        // Explicit `max_turns` from an old gateway round-trips intact on a new client.
        let with: ExactCall = serde_json::from_value(json!({
            "type": "provider_turn",
            "role": "planner",
            "tier": "frontier",
            "allowed_tools": ["read"],
            "max_turns": 12,
        }))
        .unwrap();
        assert_eq!(serde_json::to_value(&with).unwrap()["max_turns"], 12);

        // Explicit `null` from a mixed-version gateway also decodes as `None`.
        let with_null: ExactCall = serde_json::from_value(json!({
            "type": "provider_turn",
            "role": "planner",
            "tier": "frontier",
            "allowed_tools": ["read"],
            "max_turns": null,
        }))
        .unwrap();
        assert!(matches!(
            with_null,
            ExactCall::ProviderTurn {
                max_turns: None,
                skill: None,
                ..
            }
        ));
    }

    #[test]
    fn provider_turn_skill_round_trips_and_omits_when_absent() {
        let with_skill: ExactCall = serde_json::from_value(json!({
            "type": "provider_turn",
            "role": "architect",
            "allowed_tools": ["read"],
            "skill": "network-architecture",
        }))
        .unwrap();
        assert_eq!(
            with_skill,
            ExactCall::ProviderTurn {
                role: Role::Architect,
                tier: ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: None,
                timeout_ms: None,
                skill: Some("network-architecture".into()),
            }
        );
        let wire = serde_json::to_value(&with_skill).unwrap();
        assert_eq!(wire["skill"], "network-architecture");
        assert_eq!(
            receipt_reason("provider_turn.unknown_skill"),
            Some("provider_turn.unknown_skill")
        );
    }

    #[test]
    fn task_signals_are_closed_and_reject_unknown_or_free_text_fields() {
        let simple = TaskSignals {
            intent_class: TaskIntentClass::Change,
            issue_kind: TaskIssueKind::Bug,
            cause_unknown: false,
            repo_size_bucket: RepoSizeBucket::Small,
            touches_ui: false,
            touches_infra: false,
            touches_auth_or_data: false,
            cross_service: false,
        };
        let complex = TaskSignals {
            intent_class: TaskIntentClass::Design,
            issue_kind: TaskIssueKind::Security,
            cause_unknown: true,
            repo_size_bucket: RepoSizeBucket::Monorepo,
            touches_ui: true,
            touches_infra: true,
            touches_auth_or_data: true,
            cross_service: true,
        };
        let status_q = TaskSignals {
            intent_class: TaskIntentClass::StatusQuestion,
            ..complex
        };
        assert_eq!(simple.recommended_flow(), "desktop-coding");
        assert_eq!(complex.recommended_flow(), "desktop-issue-cycle");
        assert_eq!(status_q.recommended_flow(), "status-answer");
        assert_eq!(
            TaskSignals {
                intent_class: TaskIntentClass::Change,
                issue_kind: TaskIssueKind::Bug,
                cause_unknown: true,
                ..Default::default()
            }
            .recommended_flow(),
            "desktop-debug"
        );

        let facts = ClientStartFacts {
            task_signals: Some(complex),
        };
        let encoded = serde_json::to_value(&facts).unwrap();
        let decoded: ClientStartFacts = serde_json::from_value(encoded.clone()).unwrap();
        assert_eq!(decoded, facts);
        // Every value in `task_signals` is a closed enum string or bool — no free text.
        assert_eq!(
            encoded["task_signals"],
            json!({
                "intent_class": "design",
                "issue_kind": "security",
                "cause_unknown": true,
                "repo_size_bucket": "monorepo",
                "touches_ui": true,
                "touches_infra": true,
                "touches_auth_or_data": true,
                "cross_service": true,
            })
        );

        // Unknown / free-text fields on `TaskSignals` and `ClientStartFacts` are rejected.
        let mut with_free_text = encoded.clone();
        with_free_text["task_signals"]["summary"] = json!("leaked prompt text");
        assert!(serde_json::from_value::<ClientStartFacts>(with_free_text).is_err());

        let mut with_extra_fact = encoded.clone();
        with_extra_fact["raw_prompt"] = json!("secret");
        assert!(serde_json::from_value::<ClientStartFacts>(with_extra_fact).is_err());

        // Unknown enum variant is rejected.
        let mut bad_enum = encoded;
        bad_enum["task_signals"]["intent_class"] = json!("arbitrary_free_text");
        assert!(serde_json::from_value::<ClientStartFacts>(bad_enum).is_err());

        // v1/v2 StartRunRequest omits `client_facts` when `None` and deserializes without it.
        let legacy: StartRunRequest = serde_json::from_value(json!({
            "workflow_id": "desktop-coding",
            "issue": { "title": "Fix bug" },
        }))
        .unwrap();
        assert!(legacy.client_facts.is_none());
        let legacy_wire = serde_json::to_value(&legacy).unwrap();
        assert!(legacy_wire.get("client_facts").is_none(), "{legacy_wire}");
        assert!(legacy_wire.get("inputs").is_none(), "{legacy_wire}");
    }

    #[test]
    fn engine8_report_inputs_error_codes_and_review_progress_output_enforce_closed_shapes() {
        let mut receipt = crate::driver::build_receipt(vec![]);
        receipt
            .report
            .insert("outcome".into(), ReportValue::Text("no-remote".into()));
        receipt.report.insert("count".into(), ReportValue::Count(3));
        receipt
            .report
            .insert("verified".into(), ReportValue::Bool(true));
        receipt
            .report
            .insert("digest".into(), ReportValue::Text("a".repeat(64)));
        // Free text and invalid keys are dropped at serialization time.
        receipt.report.insert(
            "free_text".into(),
            ReportValue::Text("secret user prompt".into()),
        );
        receipt
            .report
            .insert("Bad Key".into(), ReportValue::Bool(true));
        let wire = serde_json::to_value(&receipt).unwrap();
        assert_eq!(
            wire["report"],
            json!({
                "count": 3,
                "digest": "a".repeat(64),
                "outcome": "no-remote",
                "verified": true,
            })
        );

        // `no-remote` is accepted on `git-commit-push.push` HygieneReceipt.
        assert!(HYGIENE_STEPS
            .iter()
            .any(|(w, s, o)| *w == "git-commit-push" && *s == "push" && o.contains(&"no-remote")));

        // StepDirective.expects_review_progress detects Q-D3 review progress output schemas.
        let mut d: StepDirective = serde_json::from_value(json!({
            "step_id": "s1",
            "step_seq": 1,
            "stage_id": "review",
            "pack_version": "p@1",
            "workflow_version": "1",
            "role": "reviewer",
            "compiled_brief": "check",
            "acceptance_checks": [],
            "max_retries": 1,
            "directive_hash": "0".repeat(64),
            "expires_at_ms": 0,
            "watermark_id": "wm",
            "output": { "report": { "progress": { "enum": ["approved", "progress", "stuck"] } } },
            "hash": { "match": "draft", "sha256": "a".repeat(64) }
        }))
        .unwrap();
        assert_eq!(d.expects_review_progress().as_deref(), Some("progress"));
        d.output = None;
        assert_eq!(d.expects_review_progress(), None);

        // Engine 9 RunSummary carries optional `reason_code` (e.g. `undo_failed`).
        let done: Decision = serde_json::from_value(json!({
            "kind": "complete",
            "body": {
                "run_id": "r-undo",
                "steps_executed": 4,
                "receipt_chain_hash": "h",
                "outcome": "not_delivered",
                "reason_code": "undo_failed"
            }
        }))
        .unwrap();
        let Decision::Complete(summary) = done else {
            panic!("expected complete")
        };
        assert_eq!(summary.outcome, Some(RunOutcome::NotDelivered));
        assert_eq!(summary.reason_code.as_deref(), Some("undo_failed"));

        // New gateway/cell ErrorCodes round-trip cleanly.
        for (code, wire_str) in [
            (ErrorCode::ChildOutcomeMismatch, "child_outcome_mismatch"),
            (ErrorCode::StaleBookmark, "stale_bookmark"),
            (ErrorCode::MissingInputs, "missing_inputs"),
            (ErrorCode::UnexpectedItems, "unexpected_items"),
            (ErrorCode::InvalidItems, "invalid_items"),
            (ErrorCode::ClientUpdateRequired, "client_update_required"),
            (
                ErrorCode::ProtocolUpdateRequired,
                "PROTOCOL.UPDATE_REQUIRED",
            ),
        ] {
            assert_eq!(code.as_str(), wire_str);
            let encoded = serde_json::to_value(code).unwrap();
            assert_eq!(encoded, json!(wire_str));
            assert_eq!(serde_json::from_value::<ErrorCode>(encoded).unwrap(), code);
        }
    }

    #[test]
    fn step_receipt_hashes_and_await_human_binds_enforce_closed_formats() {
        let h1 = "a".repeat(64);
        let h2 = "0123456789abcdef".repeat(4);
        let mut receipt = crate::driver::build_receipt(vec![]);
        receipt.hashes.insert("plan".into(), h1.clone());
        receipt.hashes.insert("patch".into(), h2.clone());
        // Invalid values/keys must be stripped at serialization time, never sent on the wire.
        receipt.hashes.insert("bad_upper".into(), "A".repeat(64));
        receipt
            .hashes
            .insert("free_text".into(), "secret user text".into());
        receipt
            .hashes
            .insert("bad key with space".into(), h1.clone());
        let wire = serde_json::to_value(&receipt).unwrap();
        assert_eq!(
            wire["hashes"],
            json!({
                "patch": h2,
                "plan": h1,
            })
        );

        // At most MAX_RECEIPT_HASHES (4) valid entries serialize.
        let mut many = crate::driver::build_receipt(vec![]);
        for idx in 0..6 {
            many.hashes.insert(format!("h{idx}"), format!("{idx:064x}"));
        }
        let many_wire = serde_json::to_value(&many).unwrap();
        assert_eq!(
            many_wire["hashes"].as_object().unwrap().len(),
            MAX_RECEIPT_HASHES
        );

        // Empty or all-invalid hashes are omitted completely.
        let mut only_bad = crate::driver::build_receipt(vec![]);
        only_bad.hashes.insert("plan".into(), "not-64-hex".into());
        let bad_wire = serde_json::to_value(&only_bad).unwrap();
        assert!(bad_wire.get("hashes").is_none(), "{bad_wire}");

        // AwaitHumanDirective deserializes with or without binds.
        let with_binds: AwaitHumanDirective = serde_json::from_value(json!({
            "wait_id": "w-bind",
            "step_seq": 4,
            "stage_id": "plan",
            "kind": "plan_decision",
            "question": "Approve?",
            "options": [{"id": "approve", "label": "Approve"}],
            "expires_at_ms": 0,
            "binds": "plan"
        }))
        .unwrap();
        assert_eq!(with_binds.binds.as_ref().map(WaitBinds::name), Some("plan"));
        assert_eq!(
            with_binds
                .binds
                .as_ref()
                .and_then(WaitBinds::expected_sha256),
            None
        );

        let structured_binds: AwaitHumanDirective = serde_json::from_value(json!({
            "wait_id": "w-bind-obj",
            "step_seq": 4,
            "stage_id": "confirm",
            "kind": "plan_decision",
            "question": "Approve?",
            "options": [{"id": "yes", "label": "Yes"}],
            "expires_at_ms": 0,
            "binds": {
                "name": "draft",
                "sha256": h1
            }
        }))
        .unwrap();
        assert_eq!(
            structured_binds.binds.as_ref().map(WaitBinds::name),
            Some("draft")
        );
        assert_eq!(
            structured_binds
                .binds
                .as_ref()
                .and_then(WaitBinds::expected_sha256),
            Some(h1.as_str())
        );

        let legacy_wait: AwaitHumanDirective = serde_json::from_value(json!({
            "wait_id": "w-old",
            "step_seq": 1,
            "stage_id": "plan",
            "kind": "plan_decision",
            "question": "Approve?",
            "options": [],
            "expires_at_ms": 0
        }))
        .unwrap();
        assert_eq!(legacy_wait.binds, None);
    }
}
