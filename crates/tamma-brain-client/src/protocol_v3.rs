//! Protocol v3 wire DTOs (Full-mode Brain-driven flows, Story D14-1).
//!
//! A field-for-field mirror of `tamma-brain-protocol::v1` (the v3 additions) and of
//! `BrainCellDtos.cs`. Re-exported from [`crate::protocol`], so callers name them
//! `protocol::FireTriggerRequest` like every other wire type. Every field added to an existing
//! v1/v2 DTO is optional and omitted when unset, so v1/v2 bodies are byte-for-byte unchanged.
//!
//! Fact structs are closed (`deny_unknown_fields`): they carry counts, booleans and closed
//! values, never paths, file names, commands or code.

use serde::{Deserialize, Serialize};

use crate::protocol::{limits, Decision, ModelTier, RunContext, StartRunResponse};

/// Protocol v3: resolved `workflow_id`, preflight `await_human` on start, narration cues, the
/// triggers API, mid-run intervention and fact-reporting receipts.
pub const PROTOCOL_VERSION_V3: &str = "v3";

/// Inclusive upper bound of `autonomy_dial` (`0..=100`). `101..=255` is refused, never clamped.
pub const MAX_AUTONOMY_DIAL: u8 = 100;

/// Upper bound of every hygiene count on the wire (TammaBrain `HygieneCount`).
pub const MAX_HYGIENE_COUNT: u32 = 100_000;

/// The local-only code recorded when a hygiene count is over [`MAX_HYGIENE_COUNT`]. It is
/// never put in `notes` or any other wire field.
pub const HYGIENE_COUNT_OUT_OF_RANGE: &str = "hygiene.count_out_of_range";

/// Client capability flags (start and trigger requests).
pub mod capabilities {
    /// Master activation flag for Full-mode v3 Brain-driven flows.
    pub const FULL_V3: &str = "full_v3";
    pub const NARRATION: &str = "narration";
    pub const INTERVENE: &str = "intervene";
    pub const DONE_FACTS: &str = "done_facts";
    pub const PROJECT_PROBE: &str = "project_probe";
    pub const NEW_PROJECT: &str = "new_project";
    pub const ACCEPTANCE: &str = "acceptance";
    pub const FILE_ISSUE: &str = crate::protocol::CAPABILITY_FILE_ISSUE;
}

/// Allowlisted factual refusal reasons reported on step receipts (v3).
pub mod receipt_reasons {
    pub const VERIFY_GATE_PIN_BROKEN: &str = "verify_gate.pin_broken";
    pub const VERIFY_GATE_CONFINEMENT_FAILED: &str = "verify_gate.confinement_failed";
}

/// Bounds of the v3 fields (TammaBrain `limits`).
pub mod v3_limits {
    pub const MAX_OPEN_INTERRUPTIONS: usize = 32;
    pub const MAX_SUPPORTED_TOOLS: usize = 64;
    pub const MAX_PROVIDERS: usize = 16;
    pub const MAX_MODELS_PER_PROVIDER: usize = 32;
    pub const MAX_CAPABILITIES: usize = 16;
    pub const MAX_CAPABILITY_CHARS: usize = 32;
    pub const MAX_LANGUAGES: usize = 32;
    pub const MAX_INSTRUCTION_KINDS: usize = 32;
    pub const MAX_PROJECT_IDS: usize = 128;
    pub const MAX_CHECK_RESULTS: usize = 32;
    pub const MAX_DONE_CHECKS: usize = 32;
    pub const MAX_INTERVENTION_INSTRUCTION_CHARS: usize = 4_000;
}

// ---------------------------------------------------------------------------------------------
// Start facts
// ---------------------------------------------------------------------------------------------

/// Who started the run on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerKind {
    Person,
    Agent,
    Unattended,
}

/// An open local interruption, reported as a closed fact at start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenInterruptionRef {
    pub workflow_id: String,
    pub stage_id: String,
    /// `"stopped"` | `"cancelled"` | `"skipped"`.
    pub action: String,
    pub occurred_at_ms: u64,
}

/// One model a provider offers (TammaBrain `ModelOffer`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelOffer {
    pub model_id: String,
    pub tier: ModelTier,
    /// Relative cost weight; lower is cheaper.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_weight: Option<f32>,
}

/// A provider and its models (TammaBrain `ProviderOffer`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderOffer {
    pub provider: String,
    #[serde(default = "default_true")]
    pub healthy: bool,
    pub models: Vec<ModelOffer>,
}

fn default_true() -> bool {
    true
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Closed client facts reported at run start or trigger fire. `PartialEq` without `Eq`:
/// `provider_offers` carries `f32` cost weights.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientStartFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_kind: Option<CallerKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tutorial_completed: Option<bool>,
    /// The local autonomy dial (strictly `0..=100`), a fact for Brain. Never clamped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy_dial: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_held_locally: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_char_len: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_settled_count: Option<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_offers: Vec<ProviderOffer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_facts: Option<ProjectFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_facts: Option<ProjectCheckFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_runs_on_project: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_runs_total: Option<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_interruptions: Vec<OpenInterruptionRef>,
}

/// `autonomy_dial` must be `0..=100`; `101..=255` is refused (never clamped).
pub fn check_autonomy_dial(dial: Option<u8>) -> Result<(), &'static str> {
    if dial.is_some_and(|d| d > MAX_AUTONOMY_DIAL) {
        return Err("autonomy_dial must be in 0..=100");
    }
    Ok(())
}

/// Non-empty and within [`limits::MAX_ID_CHARS`] bytes (the gateway's check).
fn bounded(s: &str) -> bool {
    !s.is_empty() && s.len() <= limits::MAX_ID_CHARS
}

/// [`bounded`], not blank and with no control character.
fn id_ok(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= limits::MAX_ID_CHARS && !s.chars().any(char::is_control)
}

/// A closed wire token (the gateway's `is_valid_id`): non-empty, within
/// [`limits::MAX_ID_CHARS`] bytes, and only ASCII letters, digits, `-`, `_`, `.` and `:`. No
/// path, sentence or file name fits.
pub fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= limits::MAX_ID_CHARS
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// `capabilities`, when present, within [`v3_limits::MAX_CAPABILITIES`] items of at most
/// [`v3_limits::MAX_CAPABILITY_CHARS`] characters.
pub fn check_capabilities(caps: Option<&[String]>) -> Result<(), &'static str> {
    let Some(caps) = caps else { return Ok(()) };
    if caps.len() > v3_limits::MAX_CAPABILITIES
        || caps
            .iter()
            .any(|c| c.chars().count() > v3_limits::MAX_CAPABILITY_CHARS)
    {
        return Err("invalid capabilities");
    }
    Ok(())
}

impl ClientStartFacts {
    /// The gateway's checks, run before sending: a strict `autonomy_dial` and bounded lists.
    pub fn validate(&self) -> Result<(), &'static str> {
        check_autonomy_dial(self.autonomy_dial)?;
        if self.provider_offers.len() > v3_limits::MAX_PROVIDERS
            || self.provider_offers.iter().any(|p| {
                !bounded(&p.provider)
                    || p.models.len() > v3_limits::MAX_MODELS_PER_PROVIDER
                    || p.models.iter().any(|m| {
                        !bounded(&m.model_id)
                            || m.cost_weight.is_some_and(|c| !c.is_finite() || c < 0.0)
                    })
            })
        {
            return Err("invalid provider_offers");
        }
        if self.supported_tools.len() > v3_limits::MAX_SUPPORTED_TOOLS
            || self.supported_tools.iter().any(|t| !bounded(t))
        {
            return Err("invalid supported_tools");
        }
        if self.open_interruptions.len() > v3_limits::MAX_OPEN_INTERRUPTIONS
            || self.open_interruptions.iter().any(|i| {
                !bounded(&i.workflow_id)
                    || !bounded(&i.stage_id)
                    || !matches!(i.action.as_str(), "stopped" | "cancelled" | "skipped")
            })
        {
            return Err("invalid open_interruptions");
        }
        if let Some(pf) = &self.project_facts {
            pf.validate()?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Directives, narration and waits
// ---------------------------------------------------------------------------------------------

/// What kind of step a directive is, so Desktop dispatches on metadata, not `stage_id`.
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

/// Importance of a narration cue or an insistence prompt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportanceLevel {
    #[default]
    Normal,
    Important,
    Critical,
}

/// Plain-English narration Brain supplies for the chat and the status line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NarrationCue {
    pub label: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default)]
    pub importance: ImportanceLevel,
}

/// Per-step retry and turn-resume budget set by Brain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRetryPolicy {
    pub max_retries: u8,
    pub backoff_base_ms: u64,
    pub backoff_max_ms: u64,
    pub max_turn_resumes: u8,
}

/// Whether Brain authorizes the step directly or wants a person to approve it first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepApprovalMode {
    Auto,
    AlwaysAsk,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepApprovalPolicy {
    pub mode: StepApprovalMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_level: Option<u8>,
}

/// The v3 fields of a [`crate::protocol::StepDirective`] (flattened: on the wire they sit
/// beside the v1 fields and are omitted when unset).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DirectiveV3 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_kind: Option<StepKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<NarrationCue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<StepRetryPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<StepApprovalPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<String>,
}

/// Where a check requested by `ExactCall::VerifyGate` comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckSource {
    Confirmed,
    ManifestDiscovered,
    Declared,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckSpec {
    pub check_id: String,
    pub source: CheckSource,
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectProbeKind {
    GitStatus,
    GitRemote,
    ProjectType,
    AgentInstructions,
    CheckDiscovery,
    HygieneScan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HygieneOp {
    Scan,
    Propose,
    Apply,
}

/// Risk and importance Brain shows on an important wait. Brain alone decides whether to ask
/// again after a decline; Desktop keeps no pushback counter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InsistenceContext {
    pub level: ImportanceLevel,
    pub why: String,
    pub risk_summary: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_follow_up: bool,
}

/// The v3 fields of an [`crate::protocol::AwaitHumanDirective`] (flattened).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WaitV3 {
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_auto_answer: bool,
    /// Free-text answers stay on this computer; only `choice` is sent.
    #[serde(default, skip_serializing_if = "is_false")]
    pub answer_stays_local: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insistence: Option<InsistenceContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<NarrationCue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
}

/// A workflow stage (`remaining_stages`, `skipped_stage`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageRef {
    pub stage_id: String,
    pub label: String,
}

// ---------------------------------------------------------------------------------------------
// Receipt facts
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectType {
    CodeSingle,
    CodeMonorepo,
    DocsOnly,
    ConfigOnly,
    Empty,
    Unknown,
}

/// Closed project and git facts (no paths, file names or code).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_type: Option<ProjectType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_git_repo: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_remote: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_detached: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_agent_instructions: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instruction_kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
}

impl ProjectFacts {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.instruction_kinds.len() > v3_limits::MAX_INSTRUCTION_KINDS
            || self.instruction_kinds.iter().any(|k| !bounded(k))
        {
            return Err("invalid project_facts.instruction_kinds");
        }
        if self.languages.len() > v3_limits::MAX_LANGUAGES
            || self.languages.iter().any(|l| !bounded(l))
        {
            return Err("invalid project_facts.languages");
        }
        Ok(())
    }
}

/// Test/lint command-selection and pin facts (never a command or a path).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCheckFacts {
    #[serde(default)]
    pub has_confirmed_test: bool,
    #[serde(default)]
    pub test_candidate_count: u8,
    #[serde(default)]
    pub test_unambiguous: bool,
    #[serde(default)]
    pub test_pin_eligible: bool,
    #[serde(default)]
    pub has_confirmed_lint: bool,
    #[serde(default)]
    pub lint_candidate_count: u8,
    #[serde(default)]
    pub lint_unambiguous: bool,
    #[serde(default)]
    pub lint_pin_eligible: bool,
    #[serde(default)]
    pub pin_intact: bool,
}

/// The reviewer's closed verdict (`needs_discussion` is never an approval).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approved,
    ChangesRequested,
    NeedsDiscussion,
    Rejected,
    Unclear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcomeStatus {
    Passed,
    Failed,
    TimedOut,
    Skipped,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckResultFact {
    pub check_id: String,
    pub status: CheckOutcomeStatus,
    pub duration_ms: u64,
    pub timed_out: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoneGateStatus {
    Passed,
    Failed,
    Skipped,
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DoneCheckFact {
    pub gate_id: String,
    pub status: DoneGateStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreMergeFacts {
    #[serde(default)]
    pub checked_tree_matches: bool,
    #[serde(default)]
    pub secret_scan_clean: bool,
    #[serde(default)]
    pub base_current: bool,
    #[serde(default)]
    pub remote_exists: bool,
    #[serde(default)]
    pub head_detached: bool,
}

/// The v3 fields of a [`crate::protocol::StepReceipt`] (flattened beside the v1/v2 fields).
///
/// `outcome`, `counts`, `rules_added` and `files_untracked` are the top-level hygiene fields of
/// a standalone `repo-hygiene` / `git-commit-push` receipt; `hygiene` is the nested receipt of a
/// `new-project` hygiene stage. Every count is at most [`MAX_HYGIENE_COUNT`]: see
/// [`crate::protocol::StepReceipt::bound_hygiene`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReceiptV3 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<crate::protocol::HygieneCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_untracked: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_facts: Option<ProjectFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_facts: Option<ProjectCheckFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_results: Option<Vec<CheckResultFact>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_checks: Option<Vec<DoneCheckFact>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premerge_facts: Option<PreMergeFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hygiene: Option<crate::protocol::HygieneReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_verdict: Option<ReviewVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported_tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timed_out: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts_used: Option<u8>,
    /// The autonomy dial when it changed mid-run (strictly `0..=100`, never clamped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy_dial: Option<u8>,
}

impl ReceiptV3 {
    /// The free-string facts are closed or bounded before they leave the device: `outcome` is
    /// one of the hygiene contract's outcomes, ids, reason codes and tool names are wire
    /// tokens ([`is_token`]), and every list is within the gateway's limit.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self
            .outcome
            .as_deref()
            .is_some_and(|o| !crate::protocol::is_hygiene_outcome(o))
        {
            return Err("receipt outcome is not a hygiene outcome");
        }
        if let Some(results) = &self.check_results {
            if results.len() > v3_limits::MAX_CHECK_RESULTS
                || results.iter().any(|r| !is_token(&r.check_id))
            {
                return Err("invalid check_results");
            }
        }
        if let Some(done) = &self.done_checks {
            if done.len() > v3_limits::MAX_DONE_CHECKS
                || done.iter().any(|d| {
                    !is_token(&d.gate_id) || d.reason_code.as_deref().is_some_and(|r| !is_token(r))
                })
            {
                return Err("invalid done_checks");
            }
        }
        if let Some(tools) = &self.unsupported_tools {
            if tools.len() > v3_limits::MAX_SUPPORTED_TOOLS || tools.iter().any(|t| !is_token(t)) {
                return Err("invalid unsupported_tools");
            }
        }
        if let Some(pf) = &self.project_facts {
            pf.validate()?;
        }
        if self.hygiene.as_ref().is_some_and(|h| !h.is_contract()) {
            return Err("invalid hygiene");
        }
        check_autonomy_dial(self.autonomy_dial)
    }

    /// Whether any top-level or nested hygiene count is over [`MAX_HYGIENE_COUNT`].
    pub fn hygiene_count_out_of_range(&self) -> bool {
        let over = |n: u32| n > MAX_HYGIENE_COUNT;
        self.counts.is_some_and(|c| c.out_of_range())
            || self.rules_added.is_some_and(over)
            || self.files_untracked.is_some_and(over)
            || self
                .hygiene
                .as_ref()
                .is_some_and(|h| h.count_out_of_range())
    }
}

// ---------------------------------------------------------------------------------------------
// Triggers (`/v1/triggers/fire`, `/v1/triggers/pending`)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    ProjectAdded,
    ProjectOpened,
    ProjectRemoved,
    RepoPulled,
    IssueQueued,
    ManualProjectCheck,
    QueuedWorkReady,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullSource {
    /// New commits arrived while Desktop was running.
    LivePull,
    /// New commits arrived while Desktop was closed, seen when the project opened.
    OnProjectOpen,
}

/// Closed facts about a pull: counts and booleans, never an OID, path or diff. No `Default`, so
/// `source` is always stated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullFacts {
    pub source: PullSource,
    pub commits_received: u32,
    pub files_changed: u32,
    pub ignore_files_changed: bool,
    pub hygiene_relevant_files_changed: bool,
    pub tracked_files_added: bool,
    /// Checkout-local counter, one up per observed pull.
    pub hygiene_seq: u64,
}

/// `POST /v1/triggers/fire`. `PartialEq` without `Eq`: `client_facts` carries `f32` weights.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FireTriggerRequest {
    pub trigger: TriggerKind,
    pub run_context: RunContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_fire_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_id: Option<String>,
    /// `Some` iff `trigger` is `repo_pulled`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_facts: Option<PullFacts>,
    /// Required, non-empty idempotency key. A transport retry reuses it.
    pub client_request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_facts: Option<ClientStartFacts>,
}

impl FireTriggerRequest {
    /// The gateway's checks (HTTP 400 there): a non-empty `client_request_id`, `pull_facts`
    /// exactly when the trigger is `repo_pulled`, bounded ids and valid client facts.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !id_ok(&self.client_request_id) {
            return Err("client_request_id is required and must be non-empty");
        }
        match (self.trigger, &self.pull_facts) {
            (TriggerKind::RepoPulled, None) => {
                return Err("pull_facts is required when trigger is repo_pulled")
            }
            (t, Some(_)) if t != TriggerKind::RepoPulled => {
                return Err("pull_facts is only allowed when trigger is repo_pulled")
            }
            _ => {}
        }
        if !self.run_context.is_bounded() {
            return Err("invalid run_context");
        }
        if self.trigger_fire_id.as_deref().is_some_and(|s| !id_ok(s)) {
            return Err("invalid trigger_fire_id");
        }
        if self.queue_id.as_deref().is_some_and(|s| !id_ok(s)) {
            return Err("invalid queue_id");
        }
        check_capabilities(self.capabilities.as_deref())?;
        if let Some(facts) = &self.client_facts {
            facts.validate()?;
        }
        Ok(())
    }
}

/// Brain's answer to `POST /v1/triggers/fire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "body", rename_all = "snake_case")]
pub enum TriggerDecision {
    StartRun(Box<StartRunResponse>),
    AttachExisting {
        run_id: String,
        workflow_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        narration: Option<NarrationCue>,
    },
    Queued {
        queue_id: String,
        workflow_id: String,
        position: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        narration: Option<NarrationCue>,
    },
    Deferred {
        retry_after_ms: u64,
        reason_code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        narration: Option<NarrationCue>,
    },
    NoOp {
        reason_code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        narration: Option<NarrationCue>,
    },
}

/// `POST /v1/triggers/pending`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingTriggersRequest {
    pub device_id: String,
    pub project_ids: Vec<String>,
}

impl PendingTriggersRequest {
    /// The gateway's rules: a wire `device_id`, at most [`v3_limits::MAX_PROJECT_IDS`] project
    /// ids, each non-empty, within [`limits::MAX_RUN_CONTEXT_FIELD_CHARS`] and with no control
    /// character.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !id_ok(&self.device_id) {
            return Err("invalid device_id");
        }
        if self.project_ids.len() > v3_limits::MAX_PROJECT_IDS
            || self.project_ids.iter().any(|p| {
                p.trim().is_empty()
                    || p.len() > limits::MAX_RUN_CONTEXT_FIELD_CHARS
                    || p.chars().any(char::is_control)
            })
        {
            return Err("invalid project_ids");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingTriggerKind {
    QueuedWork,
    PullHygieneFollowUp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DueTrigger {
    pub kind: PendingTriggerKind,
    pub trigger_fire_id: String,
    pub project_id: String,
    pub workflow_id: String,
    /// `Some` iff `kind` is `queued_work`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_id: Option<String>,
    pub narration: NarrationCue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingTriggersResponse {
    pub protocol_version: String,
    pub due: Vec<DueTrigger>,
    pub next_poll_ms: u64,
}

// ---------------------------------------------------------------------------------------------
// Intervention (`/v1/workflows/intervene`)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterventionKind {
    Steer,
    SkipStep,
    Replan,
    SwitchFlow,
}

/// `POST /v1/workflows/intervene`. The instruction is scrubbed on the wire like an answer
/// (credentials and home folders never leave), and `Debug` never prints it or the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterveneRequest {
    pub run_token: String,
    pub kind: InterventionKind,
    #[serde(serialize_with = "scrub_instruction")]
    pub instruction: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_request_id: Option<String>,
}

fn scrub_instruction<S: serde::Serializer>(v: &str, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&crate::scrub::scrub_clipped(
        v,
        v3_limits::MAX_INTERVENTION_INSTRUCTION_CHARS,
    ))
}

impl std::fmt::Debug for InterveneRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InterveneRequest")
            .field("kind", &self.kind)
            .field("has_instruction", &!self.instruction.is_empty())
            .field("client_request_id", &self.client_request_id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterveneResponse {
    pub protocol_version: String,
    pub run_token: String,
    pub decision: Decision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<NarrationCue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remaining_stages: Vec<StageRef>,
}
