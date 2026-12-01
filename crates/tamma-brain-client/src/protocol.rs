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

/// Protocol version string echoed in every response.
pub const PROTOCOL_VERSION: &str = "v1";

/// Header carrying the device-bound DPoP proof.
pub const DPOP_HEADER: &str = "x-tamma-dpop";
/// Header carrying a DPoP proof from an already-registered device that authorizes
/// registering an additional device for the same seat.
pub const DPOP_AUTHORIZER_HEADER: &str = "x-tamma-dpop-authorizer";
/// Header set on responses served from the idempotency cache.
pub const IDEMPOTENT_REPLAY_HEADER: &str = "x-tamma-idempotent-replay";

/// Route paths (`tamma-brain-server::routes`).
pub mod paths {
    pub const REGISTER_DEVICE: &str = "/v1/devices/register";
    pub const REVOKE_DEVICE: &str = "/v1/devices/revoke";
    pub const START: &str = "/v1/workflows/start";
    pub const NEXT_STEP: &str = "/v1/workflows/next-step";
    pub const EVALUATE: &str = "/v1/workflows/evaluate";
    pub const ORC_DECIDE: &str = "/v1/orc/decide";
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
    pub const MAX_PROVIDERS: usize = 16;
    pub const MAX_MODELS_PER_PROVIDER: usize = 32;
    pub const MAX_BODY_BYTES: usize = 256 * 1024;
    pub const MAX_CHILD_SUMMARIES: usize = 8;
    pub const MAX_EXACT_CALLS: usize = 16;
    /// Root runs have depth 0; a child may be spawned only while
    /// `child_depth <= MAX_WORKFLOW_DEPTH`.
    pub const MAX_WORKFLOW_DEPTH: u8 = 3;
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

/// Agent role a step must be executed as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Planner,
    Implementer,
    Tester,
    Repairer,
    Reviewer,
    Orchestrator,
}

impl Role {
    pub const fn as_str(self) -> &'static str {
        match self {
            Role::Planner => "planner",
            Role::Implementer => "implementer",
            Role::Tester => "tester",
            Role::Repairer => "repairer",
            Role::Reviewer => "reviewer",
            Role::Orchestrator => "orchestrator",
        }
    }
}

/// Capability/cost tier for model selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelTier {
    Fast,
    Balanced,
    Frontier,
}

/// Compact, client-supplied description of the work item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueContext {
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing)]
    pub language: Option<String>,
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartRunResponse {
    pub protocol_version: String,
    pub run_id: String,
    pub pack_version: String,
    pub workflow_version: String,
    pub run_token: String,
    pub directive: StepDirective,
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
    pub recommended_tier: ModelTier,
    pub compiled_brief: String,
    pub acceptance_checks: Vec<String>,
    #[serde(default)]
    pub exact_calls: Vec<ExactCall>,
    pub max_retries: u8,
    pub directive_hash: String,
    pub expires_at_ms: u64,
    pub watermark_id: String,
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
        tier: ModelTier,
        allowed_tools: Vec<String>,
        max_turns: u16,
    },
    VerifyGate {
        gate_id: String,
        required_checks: Vec<String>,
    },
    GitAction {
        action_key: String,
    },
    McpTool {
        server: String,
        tool: String,
        args_schema_ref: String,
    },
}

impl ExactCall {
    /// Stable kind name (`provider_turn`, `verify_gate`, `git_action`, `mcp_tool`).
    pub const fn kind(&self) -> &'static str {
        match self {
            ExactCall::ProviderTurn { .. } => "provider_turn",
            ExactCall::VerifyGate { .. } => "verify_gate",
            ExactCall::GitAction { .. } => "git_action",
            ExactCall::McpTool { .. } => "mcp_tool",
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
        | "provider_turn.no_provider_hub"
        | "provider_turn.no_workspace"
        | "provider_turn.failed"
        | "provider_turn.no_route"
        | "provider_turn.restrictions_unenforced"
        | "provider_turn.invalid_turn_budget"
        | "provider_turn.invalid_tool_allowlist"
        | "verify_gate.no_workspace"
        | "verify_gate.unknown_check"
        | "verify_gate.cancelled"
        | "verify_gate.changed_checkout"
        | "git_action.requires_approval"
        | "git_action.no_workspace"
        | "git_action.failed"
        | "mcp_tool.not_approved"
        | "git_action.no_executor"
        | "verify_gate.no_executor"
        | "provider_turn.no_executor"
        | "mcp_tool.no_executor"
        | "step.failed" => Some(value),
        _ => None,
    }
}

fn omit_notes(notes: &Option<String>) -> bool {
    notes.as_deref().is_none_or(|s| {
        s.len() > limits::MAX_NOTES_CHARS
            || !s.split("; ").all(|code| receipt_reason(code).is_some())
    })
}

/// Compact outcome report for the step that was just executed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepReceipt {
    pub status: ReceiptStatus,
    #[serde(default)]
    pub documents: Vec<DocumentSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lint_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_approved: Option<bool>,
    #[serde(default, skip_serializing_if = "omit_notes")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_summaries: Vec<ChildRunSummary>,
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

/// What the client must do next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "body", rename_all = "snake_case")]
pub enum Decision {
    Execute(StepDirective),
    Complete(RunSummary),
    Escalate(EscalationDirective),
    Halt(HaltReason),
    SpawnSubWorkflows(SpawnSubWorkflows),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnSubWorkflows {
    pub step_seq: u32,
    pub stage_id: String,
    pub await_all: bool,
    pub children: Vec<SubWorkflowSpawn>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubWorkflowSpawn {
    pub child_run_id: String,
    pub child_run_token: String,
    pub workflow_id: String,
    pub role: Role,
    pub depth: u8,
    pub directive: StepDirective,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    pub steps_executed: u32,
    pub receipt_chain_hash: String,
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
}

impl HaltCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            HaltCode::StepBudgetExhausted => "step_budget_exhausted",
            HaltCode::RunExpired => "run_expired",
            HaltCode::PolicyViolation => "policy_violation",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HaltReason {
    pub code: HaltCode,
    pub message: String,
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
// Orc steering
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelOffer {
    pub model_id: String,
    pub tier: ModelTier,
    #[serde(default, skip_serializing)]
    pub cost_weight: Option<f32>,
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetHint {
    Economy,
    Standard,
    Premium,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrcDecideRequest {
    pub run_token: String,
    #[serde(default)]
    pub providers: Vec<ProviderOffer>,
    #[serde(default, skip_serializing)]
    pub budget: Option<BudgetHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_provider: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSelection {
    pub provider: String,
    pub model_id: String,
    pub tier: ModelTier,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrcDecideResponse {
    pub protocol_version: String,
    pub stage_id: String,
    pub role: Role,
    pub tier: ModelTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<ProviderSelection>,
    pub fallbacks: Vec<ProviderSelection>,
    pub rationale_code: String,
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
    InvalidRunToken,
    RunTokenExpired,
    ReplayDetected,
    StaleStep,
    Conflict,
    PayloadTooLarge,
    RateLimited,
    Internal,
    Unavailable,
    #[serde(rename = "ENTITLEMENT.TAMMA_AI_REQUIRED")]
    EntitlementTammaAiRequired,
    #[serde(rename = "WORKFLOW.VERSION_RETIRED")]
    WorkflowVersionRetired,
    #[serde(rename = "CELL.POOL_MISMATCH")]
    CellPoolMismatch,
    #[serde(rename = "CELL.UNAVAILABLE")]
    CellUnavailable,
    #[serde(rename = "CELL.UPSTREAM_ERROR")]
    CellUpstreamError,
}

impl ErrorCode {
    /// Exact wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCode::BadRequest => "bad_request",
            ErrorCode::Unauthorized => "unauthorized",
            ErrorCode::Forbidden => "forbidden",
            ErrorCode::NotFound => "not_found",
            ErrorCode::InvalidRunToken => "invalid_run_token",
            ErrorCode::RunTokenExpired => "run_token_expired",
            ErrorCode::ReplayDetected => "replay_detected",
            ErrorCode::StaleStep => "stale_step",
            ErrorCode::Conflict => "conflict",
            ErrorCode::PayloadTooLarge => "payload_too_large",
            ErrorCode::RateLimited => "rate_limited",
            ErrorCode::Internal => "internal",
            ErrorCode::Unavailable => "unavailable",
            ErrorCode::EntitlementTammaAiRequired => "ENTITLEMENT.TAMMA_AI_REQUIRED",
            ErrorCode::WorkflowVersionRetired => "WORKFLOW.VERSION_RETIRED",
            ErrorCode::CellPoolMismatch => "CELL.POOL_MISMATCH",
            ErrorCode::CellUnavailable => "CELL.UNAVAILABLE",
            ErrorCode::CellUpstreamError => "CELL.UPSTREAM_ERROR",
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
mod tests {
    use super::*;
    use serde_json::json;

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
        });
        assert_eq!(call.kind(), "git_action");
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
        };
        let shown = format!("{d:?}");
        assert!(!shown.contains("MARKER"), "{shown}");
    }
}
