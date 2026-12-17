# Full Mode: Brain-Driven Flows — Architecture

**Status:** Draft (pending owner decisions in Lawh)  
**Date:** 2026-12-17  
**Repos:**
- Desktop: `Tam-ma/tamma-desktop` (`crates/tamma-brain-client`, `crates/tammad`, `crates/tamma-workflows`, `crates/tamma-decide`)
- Gateway & Protocol: `Tam-ma/tamma-brain` (`crates/tamma-brain-protocol`, `crates/tamma-brain-server`, `crates/tamma-brain-router`)
- Brain / Elsa Cells: `Tam-ma/tamma` (`apps/tamma-elsa/src/Tamma.ElsaServer/BrainCell`, `Workflows`, `Endpoints`)

**Companion docs:** [Product Spec](../spec/FULL-MODE-BRAIN-DRIVEN.md) · [Epic D13 Stories](../stories/epic-D13/README.md) · [Repo Hygiene Contract](../spec/REPO-HYGIENE-CONTRACT.md)

---

## 1. System Topology and Core Invariant

In Full mode (`Engine::Full`), all workflow control lives in the **Elsa Brain Cell**, mediated by the stateless **TammaBrain Gateway**. **Desktop** is a fact-measuring, directive-executing, chat-narrating runtime.

```mermaid
flowchart LR
    subgraph Desktop["Desktop (tammad + tamma-workflows + tamma-brain-client)"]
        UI["Chat / UI / CLI"]
        ORC["Orchestrator (Narration, Stop, Intervene, Triggers)"]
        DRV["RemoteRunDriver (v3 Step Loop)"]
        EXEC["DaemonExecutor (Facts, Probes, Tools, Git, Checks)"]
        DIAL["Local Action Catalog & Dial (safety boundary)"]
        UI <--> ORC
        ORC <--> DRV
        DRV <--> EXEC
        EXEC -. "action level check (Row 15-16)" .-> DIAL
    end

    subgraph Gateway["TammaBrain Gateway (tamma-brain-server)"]
        API["Seat API /v1/workflows/* & /v1/triggers/*"]
        SEAL["AEAD run_token + DPoP + HMAC Signer"]
        API <--> SEAL
    end

    subgraph Elsa["Brain / Elsa Cell (Tamma.ElsaServer)"]
        EP["/internal/brain/v1/* (BrainCellEndpoints)"]
        BR["BrainCellBridgeService (Workflow Router)"]
        WF["Elsa Workflows (desktop-work, new-project, desktop-coding, desktop-debug, repo-hygiene)"]
        SCHED["TenantScheduledTriggerService (Cron Schedules)"]
        EP <--> BR
        BR <--> WF
        SCHED --> BR
    end

    DRV -- "DPoP + scrubbed/closed facts" --> API
    SEAL -- "HMAC-signed internal DTOs" --> EP
```

### Non-Negotiable Invariants Preserved

1. **Zero source code on the wire:** `IssueContext` and `RespondRequest.answer` continue through `crate::scrub`. All new fact structs (`ProjectFacts`, `ProjectCheckFacts`, `CheckResultFact`, `DoneCheckFact`, `PreMergeFacts`) carry **only** closed enums, booleans, counts, durations, or SHA-256 digests—never file paths, filenames, shell commands, diffs, or secrets.
2. **RAM-only directives:** `StepDirective` remains volatile (moved into the executor task and dropped before building the receipt; `Debug` redacted).
3. **Backward compatibility via protocol v3 + capabilities:** Desktop requests `PROTOCOL_VERSION_V3 = "v3"` via `x-tamma-protocol-version` and advertises capabilities in `StartRunRequest.capabilities` (already passed through by `tamma-brain-server` and read by `BrainCellCapabilities` in `Tamma.ElsaServer`). `Engine::Lite` and older v1/v2 clients remain unaffected.
4. **Single Brain run per user intent:** No Desktop wrapper row chaining two separate Brain runs (`requirements` → `issue-cycle`). One root Brain run owns the full lifecycle.

---

## 2. Wire Protocol Changes (`crates/tamma-brain-client/src/protocol.rs`)

All additions mirror identically across `crates/tamma-brain-client/src/protocol.rs` (Desktop), `crates/tamma-brain-protocol/src/v1.rs` + `schemas/v1/` (Gateway), and `apps/tamma-elsa/src/Tamma.ElsaServer/BrainCell/BrainCellDtos.cs` (Elsa).

### 2.1 Version, Capabilities, and Routes

```rust
pub const PROTOCOL_VERSION_V3: &str = "v3";

pub mod paths {
    // Existing routes unchanged:
    //   START, NEXT_STEP, RESPOND, EVENTS, ACTIVE, CANCEL, EVALUATE, REGISTER_DEVICE, REVOKE_DEVICE
    // New v3 routes (Full Brain only; forwarded to /internal/brain/v1/*):
    pub const TRIGGERS_FIRE: &str = "/v1/triggers/fire";
    pub const TRIGGERS_PENDING: &str = "/v1/triggers/pending";
    pub const INTERVENE: &str = "/v1/workflows/intervene";
}

pub mod capabilities {
    pub const FULL_V3: &str = "full_v3";
    pub const NARRATION: &str = "narration";
    pub const INTERVENE: &str = "intervene";
    pub const DONE_FACTS: &str = "done_facts";
    pub const PROJECT_PROBE: &str = "project_probe";
    pub const NEW_PROJECT: &str = "new_project";
    pub const ACCEPTANCE: &str = "acceptance";     // already in BrainCellCapabilities
    pub const FILE_ISSUE: &str = "file_issue";     // already in BrainCellCapabilities
}
```

### 2.2 Triggers API (`/v1/triggers/fire` and `/v1/triggers/pending`)

Replaces hardcoded Desktop triggers, schedules, and deduplication cooldowns (Audit Rows 21, 22, 43).

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    ProjectAdded,
    ProjectOpened,
    ProjectRemoved,
    IssueQueued,
    ManualProjectCheck,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FireTriggerRequest {
    pub trigger: TriggerKind,
    pub run_context: RunContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_facts: Option<ClientStartFacts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "body", rename_all = "snake_case")]
pub enum TriggerDecision {
    /// Brain started a workflow (e.g. `new-project`) and returns its first directive.
    StartRun(StartRunResponse),
    /// An active run already exists for this (seat, project, workflow); attach narration to it.
    AttachExisting {
        run_id: String,
        workflow_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        narration: Option<NarrationCue>,
    },
    /// Brain decided not to start (e.g. cooldown active, or project_removed paused schedules).
    NoOp {
        reason_code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        narration: Option<NarrationCue>,
    },
}

/// Polling / long-poll check for server-owned scheduled triggers due on this device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingTriggersRequest {
    pub device_id: String,
    /// Opaque project_ids currently attached on this Desktop instance.
    pub project_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingTriggersResponse {
    pub protocol_version: String,
    pub due: Vec<DueTrigger>,
    /// Brain-controlled interval before polling again.
    pub next_poll_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DueTrigger {
    pub trigger_fire_id: String,
    pub project_id: String,
    pub workflow_id: String,
    pub schedule_kind: String, // e.g. "repo_hygiene_weekly"
    pub narration: NarrationCue,
}
```

### 2.3 `StartRunRequest` and `ClientStartFacts`

Desktop stops selecting workflows or blocking runs on pre-start gates; it sends `workflow_id: "auto"` (or a trigger-supplied ID) plus closed local facts (Audit Rows 1–9, 17–20, 35, 38, 40–42, 48).

```rust
// Additions to StartRunRequest:
pub struct StartRunRequest {
    /// `"auto"` lets Brain choose the workflow; any server-known ID is accepted.
    pub workflow_id: String,
    pub issue: IssueContext,
    pub client_request_id: Option<String>,
    pub protocol_version: Option<String>,
    pub run_context: Option<RunContext>,
    /// Mirroring TammaBrain PR #43 / BrainCellCapabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    /// Closed local facts for Brain routing and preflight decisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_facts: Option<ClientStartFacts>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerKind {
    Person,
    Agent,
    Unattended,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientStartFacts {
    pub caller_kind: Option<CallerKind>,
    pub tutorial_completed: Option<bool>,
    /// Current local autonomy dial (0..=100), reported as fact.
    pub autonomy_dial: Option<u8>,
    /// Whether this request's full text is held locally on device (for long/private prompts).
    pub request_held_locally: Option<bool>,
    pub request_char_len: Option<u32>,
    pub chat_settled_count: Option<u16>,
    /// Closed summary of available local provider accounts (reusing OrcDecide ProviderOffer shape).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_offers: Vec<ProviderOffer>,
    /// Tool identifiers supported by this Desktop build.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_facts: Option<ProjectFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_facts: Option<ProjectCheckFacts>,
    /// Issue queue facts when origin == Issue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_runs_on_project: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_runs_total: Option<u16>,
}
```

### 2.4 `StepDirective`, `ExactCall`, and Narration Cues

Replaces stage-name branching, hardcoded check tables, hardcoded timeouts/polls, ignored `max_retries`, and hardcoded reviewer prompt suffixes (Audit Rows 28–36, 42, 44–47).

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportanceLevel {
    Normal,
    Important,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NarrationCue {
    /// Short plain-English label for UI/status (e.g. "Repository hygiene").
    pub label: String,
    /// Plain-English message the Orchestrator narrates in chat.
    pub message: String,
    /// Optional explanation of why this step matters (used for Important/Critical steps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default)]
    pub importance: ImportanceLevel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRetryPolicy {
    pub max_retries: u8,
    pub backoff_base_ms: u64,
    pub backoff_max_ms: u64,
    /// Replaces hardcoded 2 interrupted-turn resumes (Row 31).
    pub max_turn_resumes: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepApprovalMode {
    /// Brain says run directly (still bounded by local dial if Row 15 Option A is chosen).
    FollowDial,
    /// Brain says no human confirmation needed beyond action-level policy.
    Auto,
    /// Brain requires human approval before execution.
    AlwaysAsk,
    /// Brain requires human approval with insist-once posture.
    Insist,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepApprovalPolicy {
    pub mode: StepApprovalMode,
    /// Action Catalog id (e.g. `"test.run"`, `"git.push"`, `"repo.untrack"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    /// Expected Action Catalog level (e.g. 30 for `test.run`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_level: Option<u8>,
}

// New optional fields on StepDirective (all #[serde(default)] for v1/v2 compat):
pub struct StepDirective {
    // ... existing fields (step_id, step_seq, stage_id, pack_version, workflow_version,
    //     role, recommended_tier, compiled_brief, acceptance_checks, exact_calls,
    //     max_retries, directive_hash, expires_at_ms, watermark_id) ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_kind: Option<StepKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<NarrationCue>,
    /// Per-step execution timeout in milliseconds (replaces 15m / 10m Desktop constants).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Poll interval while waiting on async state (replaces 250ms / 15s Desktop constants).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<StepRetryPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<StepApprovalPolicy>,
    /// Structured output format name for ProviderTurn (replaces Row 46 appended reviewer JSON text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<String>,
}
```

#### Extended `ExactCall` Variants

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExactCall {
    ProviderTurn {
        role: Role,
        tier: ModelTier,
        allowed_tools: Vec<String>,
        max_turns: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    VerifyGate {
        gate_id: String,
        required_checks: Vec<String>,
        /// Typed check specs (source + required flag + timeout); replaces Row 32/14 fixed tables.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        checks: Vec<CheckSpec>,
    },
    GitAction {
        /// One atomic effect per call (`init_repo`, `create_worktree`, `sync`, `commit`, `push`,
        /// `open_pull_request`, `merge`). Desktop never expands one key into multiple effects.
        action_key: String,
        /// Brain-chosen base branch for worktree/sync (Row 42).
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
    /// Runs local read-only project inspection and returns closed `ProjectFacts` + `ProjectCheckFacts`.
    ProjectProbe {
        probes: Vec<ProjectProbeKind>,
    },
    /// Runs a step of the repo-hygiene contract (`scan`, `propose`, `apply`).
    HygieneAction {
        action: HygieneOp,
    },
    /// Measures local completion checks and returns `Vec<DoneCheckFact>` before Brain emits `Complete`.
    DoneFacts {
        checks: Vec<String>,
    },
    /// Executes a tracker mutation (e.g. `close_issue`, `label_issue`) decided by Brain (Row 39).
    TrackerAction {
        action: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckSource {
    Confirmed,
    ManifestDiscovered,
    Declared,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckSpec {
    pub check_id: String,          // e.g. "test", "lint", "build"
    pub source: CheckSource,
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectProbeKind {
    GitStatus,
    GitRemote,
    ProjectType,
    AgentInstructions,
    CheckDiscovery,
    HygieneScan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HygieneOp {
    Scan,
    Propose,
    Apply,
}
```

### 2.5 `AwaitHumanDirective`, `RespondRequest`, and `InterveneRequest`

Supports **Insist, never force**, explicit no-deadline waits, and mid-run **Intervene** (Owner Rule 3, Audit Rows 27, 37, 47).

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InsistencePolicy {
    pub level: ImportanceLevel,
    /// Plain-English explanation of why this step matters.
    pub why: String,
    /// Concrete risk shown if the user declines on first pass.
    pub risk_summary: String,
    /// Maximum pushbacks before accepting a confirmed decline (protocol cap: 1).
    pub max_pushbacks: u8,
    /// Plain-English pushback prompt shown once before accepting decline.
    pub pushback_prompt: String,
}

// Additions to AwaitHumanDirective:
pub struct AwaitHumanDirective {
    // ... existing fields ...
    /// `0` means explicitly no deadline; non-zero is honoured by Desktop (Row 27).
    pub expires_at_ms: u64,
    #[serde(default)]
    pub allow_auto_answer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insistence: Option<InsistencePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<NarrationCue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
}

// Addition to RespondRequest:
pub struct RespondRequest {
    // ... existing fields ...
    /// Set `true` when the user declined an `insist` wait after seeing the pushback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insist_acknowledged: Option<bool>,
}

/// `POST /v1/workflows/intervene`: steer, skip, or redirect an active or paused run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterventionKind {
    Steer,
    SkipStep,
    Replan,
    SwitchFlow,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterveneRequest {
    pub run_token: String,
    pub kind: InterventionKind,
    /// Scrubbed user instruction (same `scrub_answer` path as RespondRequest).
    #[serde(serialize_with = "scrub_required_answer")]
    pub instruction: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_request_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterveneResponse {
    pub protocol_version: String,
    pub run_token: String,
    /// Immediate next decision (or updated StepDirective / AwaitHuman / Complete / Halt).
    pub decision: Decision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<NarrationCue>,
}
```

### 2.6 Fact-Reporting Receipt Extensions (`StepReceipt` & `RunSummary`)

All fields are closed enums, booleans, counts, or digests—zero free-text code or paths.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectType {
    CodeSingle,
    CodeMonorepo,
    DocsOnly,
    ConfigOnly,
    Empty,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectFacts {
    pub project_type: Option<ProjectType>,
    pub is_git_repo: Option<bool>,
    pub has_remote: Option<bool>,
    pub default_branch_present: Option<bool>,
    pub head_detached: Option<bool>,
    pub has_agent_instructions: Option<bool>,
    /// Closed vocabulary: "agents_md", "claude_md", "cursorrules", "copilot_instructions".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instruction_kinds: Vec<String>,
    /// Closed language tags: "rust", "typescript", "csharp", "python", "go", "swift", etc.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCheckFacts {
    pub has_confirmed_test: bool,
    pub test_candidate_count: u8,
    pub test_unambiguous: bool,
    /// True when `test.run` (level 30) <= local dial and pin is intact.
    pub test_within_dial: bool,
    pub has_confirmed_lint: bool,
    pub lint_candidate_count: u8,
    pub lint_unambiguous: bool,
    pub lint_within_dial: bool,
    pub pin_intact: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
    pub gate_id: String, // closed DoneGate::id() values
    pub status: DoneGateStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreMergeFacts {
    pub checked_tree_matches: bool,
    pub secret_scan_clean: bool,
    pub base_current: bool,
    pub remote_exists: bool,
    pub head_detached: bool,
}

// Additions to StepReceipt:
pub struct StepReceipt {
    // ... existing fields ...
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
    pub hygiene: Option<HygieneReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_verdict_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported_tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timed_out: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts_used: Option<u8>,
}

// Additions to RunSummary:
pub struct RunSummary {
    // ... existing fields ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumption_reason: Option<String>, // Row 49
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<NarrationCue>,
}

// Additions to event_kind:
pub mod event_kind {
    // ... existing constants ...
    pub const NARRATION: &str = "narration";
    pub const INTERVENTION_APPLIED: &str = "intervention.applied";
    pub const INSIST_ACKNOWLEDGED: &str = "insist.acknowledged";
}
```

---

## 3. Audit Disposition by Group (All 49 Rows Accounted For)

Every row from `.claude/scratch/full-mode/hardcoded-audit-2026-12-17.md` (rows **1–49**) is classified as:
- **`moved`** — Decision moves to Brain (Elsa workflow/policy/trigger/router); Desktop executes directives and reports facts.
- **`kept-as-fact`** — Remains in Desktop as local fact reporting, user control propagation, or unreachable-server transport resilience.
- **`needs-owner-decision`** — Requires explicit owner decision in Lawh (Section 7 lists the exact options and recommendations).

**Totals:** 38 `moved` · 3 `kept-as-fact` · 8 `needs-owner-decision` = **49 / 49 rows**.

---

### Group 1: Which Flow Runs & Workflow Chaining (Rows 1, 2, 3, 4, 18, 20, 48)

- **Protocol changes:** `StartRunRequest.workflow_id` accepts `"auto"` (plus any server-known ID); `StartRunRequest.client_facts` carries `chat_settled_count`, `project_facts`, `caller_kind`, and closed labels. `RunSummary.next_workflow_id` is superseded for root work runs by a single unified Elsa parent workflow (`desktop-work`).
- **Moves to Brain (Elsa):**
  - New `BrainCellWorkflowRouter` in `BrainCellBridgeService.StartAsync` resolves `workflow_id: "auto"` to the appropriate workflow (`desktop-work`, `desktop-debug`, `bugfix-fast`, `parallel-feature`, `desktop-triage`, `new-project`) using `RunOrigin`, closed labels, and request intent.
  - New unified `DesktopWorkWorkflow` (`desktop-work`) runs requirements assessment/clarification as its opening phase (skipping when clear or already settled in chat) and transitions directly into `desktop-issue-cycle` / `desktop-debug` / `desktop-coding` inside **one** run—no two-run client handoff.
  - Issue-intake routing (`origin: issue`) and debug-vs-coding selection (`cause_unknown` / labels) live exclusively in Elsa policy.
- **Desktop keeps as fact-reporting:** Capturing trusted user chat text or issue metadata (scrubbed per privacy rules), counting settled chat Q&As (`chat_settled_count`), passing closed `tamma:*` labels, and holding full local request text on-device when `request_held_locally: true`.

| Row | Sev | Current Desktop Decision | Status | Target Design |
|---|---|---|---|---|
| 1 | High | `cloud_playbook` keyword routing (`orc.rs:1096-1112`) | **moved** | Delete `cloud_playbook` in Full mode; send `workflow_id: "auto"` to Brain. |
| 2 | High | 3-name `tamma-ai.*` allowlist (`engine.rs:692-703`) | **moved** | Remove 3-name gate; Desktop accepts any `workflow_id` Brain starts/returns. |
| 3 | High | Local `requirements.gate_work` holding work runs (`orc.rs:2550`) | **moved** | Brain's unified `desktop-work` workflow decides whether requirements runs first. |
| 4 | High | Two-run wrapper chaining requirements → issue-cycle (`engine.rs:7105`) | **moved** | Single Brain root run chains requirements into work via Elsa stages/sub-workflows. |
| 18 | High | "Work on issue N" always starts local `adl.issue-to-pr` (`intake.rs:51`) | **moved** | In Full mode, issue intake starts a Brain run (`origin: issue`, `workflow_id: "auto"`). |
| 20 | High | Local label + `cause_unknown` fallback picking debug/coding (`devruns/driver.rs:80`) | **moved** | Desktop sends closed labels + `cause_unknown` fact; Elsa routes 100% of dev runs. |
| 48 | Low | Orc prompt hardcoding `adl.issue-to-pr` (`orc/intent.rs:14`) | **moved** | Full-mode Orc prompt calls Brain start (`workflow_id: "auto"`), naming no local flow. |

---

### Group 2: Triggers & Schedules (Rows 21, 22, 43)

- **Protocol changes:** New `POST /v1/triggers/fire` (`TriggerKind`, `RunContext`, `TriggerDecision`) and `POST /v1/triggers/pending` (`DueTrigger`, `next_poll_ms`).
- **Moves to Brain (Elsa):**
  - `BrainCellTriggerService` in `Tamma.ElsaServer` receives `project_added`, `project_opened`, `project_removed`, and `issue_queued`.
  - `project_added` launches `DesktopNewProjectWorkflow` (`new-project`), which includes `repo-hygiene` as a step.
  - `TenantScheduledTriggerService` / `ScheduledTrigger` (already present in `Tamma.ElsaServer` and `Tamma.Data`) owns recurring project schedules (e.g., weekly hygiene), creates/enables them per Brain policy, pauses them on `project_removed`, and surfaces due runs on `/v1/triggers/pending`.
  - Active-run deduplication and `project_opened` cooldown checks run in Brain against the cell's workflow instance store.
- **Desktop keeps as fact-reporting:** Emitting `project_added` / `project_opened` / `project_removed` events from `ipc/threads.rs` to the Orchestrator, forwarding them to `/v1/triggers/fire`, and polling `/v1/triggers/pending` at Brain's `next_poll_ms` interval.

| Row | Sev | Current Desktop Decision | Status | Target Design |
|---|---|---|---|---|
| 21 | High | `project.add` directly starts local `repo-hygiene` (`ipc/threads.rs:386`) | **moved** | `project.add` notifies Orchestrator → `POST /v1/triggers/fire(project_added)` → Brain `new-project`. |
| 22 | High | `project.add` creates local weekly Monday 09:00 UTC schedule (`repo_hygiene.rs:809`) | **moved** | Brain `TenantScheduledTriggerService` owns schedules; `project_removed` pauses them. |
| 43 | Medium | Local hygiene dedup & 10-min `project-opened` cooldown (`repo_hygiene.rs:858`) | **moved** | Brain deduplicates active runs and enforces cooldown via `TriggerDecision::AttachExisting` / `NoOp`. |

---

### Group 3: Gates, Asks & Autonomy (Rows 5–17, 19, 23, 37, 39–41)

- **Protocol changes:** `ClientStartFacts` (`caller_kind`, `tutorial_completed`, `autonomy_dial`, `check_facts`, `provider_offers`, `request_char_len`), `StepDirective.approval_policy`, `AwaitHumanDirective.insistence` + `allow_auto_answer`, `ExactCall::DoneFacts` + `TrackerAction`, and `StepReceipt` fields (`check_facts`, `check_results`, `done_checks`, `premerge_facts`, `review_verdict_present`, `hygiene`).
- **Moves to Brain (Elsa):**
  - **Test-command gate (Rows 5–8, 17):** Remove `always_escalate: true` (`test_command.rs:551`) and Desktop's pre-start blocking gates. Desktop probes manifests and reports `ProjectCheckFacts`. Brain applies Owner Rule 4: auto-proceed when confirmed or when `test_unambiguous && test_within_dial && pin_intact` (`test.run` = level 30 ≤ dial 75); emit `AwaitHuman` only when missing, ambiguous, below dial, or pin changed. Brain decides unattended/agent caller policy (`caller_kind`).
  - **Tutorial gate (Row 9):** Desktop reports `tutorial_completed`; Brain decides whether to prepend an onboarding step or proceed.
  - **Intake verdict & requirements wait rules (Rows 19, 37):** Brain computes automation readiness and sets `AwaitHumanDirective.allow_auto_answer`.
  - **Repo-hygiene approval (Row 23):** Driven by Brain's `repo-hygiene` / `new-project` `approve` stage with `insistence: Insist` when secrets are detected.
  - **Issue closing, provider readiness, and request length (Rows 39–41):** Brain emits `ExactCall::TrackerAction { action: "close_issue" }` on completion; Brain evaluates `provider_offers` (so zero-LLM flows like `new-project` probes run even without every role ranked); Desktop stops rejecting >4,256-char prompts locally (holds full prompt on device, sends scrubbed/clipped preview + `request_char_len`).
  - **Completion check & delivery gates (Rows 10–14) — `needs-owner-decision`:** Recommended architecture moves verdicts to Brain while Desktop measures and reports `done_checks`, `premerge_facts`, `review_issues` + `review_verdict_present`, and `check_results`. (See Open Decision #2.)
  - **Local autonomy dial (Rows 15–16) — `needs-owner-decision`:** Recommended architecture keeps Desktop's Action Catalog + local dial as the **one agreed machine-level safety exception** (tighten-only: can turn `run` → `ask/deny` and report `ActionOutcome`, never loosen Brain's `AlwaysAsk`/`Insist`). (See Open Decision #1.)
- **Desktop keeps as fact-reporting:** Running local manifest/pin checks, secret scans (`secret-paths.v1.json`, hard refusal to push staged secrets per `REPO-HYGIENE-CONTRACT.md`), measuring the 18 done-gate facts, parsing reviewer `review_issues`, inventorying local provider accounts, and scrubbing wire text.

| Row | Sev | Current Desktop Decision | Status | Target Design |
|---|---|---|---|---|
| 5 | High | Pre-start test-command gate before Full run (`engine.rs:7113`) | **moved** | Desktop sends `ProjectCheckFacts`; Brain decides auto-run vs `AwaitHuman`. |
| 6 | High | Standalone `brain.run.start` held/stopped on test-command card (`ipc/brain.rs:164`) | **moved** | Desktop sends `caller_kind` + `ProjectCheckFacts`; Brain owns unattended/agent handling. |
| 7 | High | Test-command card hardcodes `always_escalate: true` (`test_command.rs:551`) | **moved** | Remove `always_escalate: true`; follow Action Catalog (`test.run` level 30, auto at dial 75). |
| 8 | High | Desktop drops unconfirmed test/lint commands locally (`test_command.rs:1272`) | **moved** | Desktop reports pin/confirmation facts; Brain decides run/ask/skip per Rule 4. |
| 9 | High | Hard block on Brain runs until local tutorial finishes (`ipc/brain.rs:143`) | **moved** | Desktop reports `tutorial_completed` fact; Brain decides onboarding gating. |
| 10 | High | Desktop's 18 done-checks overrule `Decision::Complete` (`completion.rs:2456`) | **needs-owner-decision** | Recommended: Desktop reports `DoneCheckFact[]` via `ExactCall::DoneFacts`; Brain decides `Complete` vs repair/ask. |
| 11 | High | Local pre-merge checks & ask before push/PR/merge (`engine.rs:7824`) | **needs-owner-decision** | Recommended: Desktop reports `PreMergeFacts` (retaining hard secret-push block); Brain decides delivery. |
| 12 | High | Private `delivery.verified && approved` flags + local ask (`brain_exec.rs:1091`) | **needs-owner-decision** | Recommended: Brain tracks verify/review state and emits `AwaitHuman(ActionApproval)`; Desktop reports `checked_tree_matches`. |
| 13 | High | Desktop computes `review_approved` from reviewer text (`brain_exec.rs:619`) | **needs-owner-decision** | Recommended: Desktop sends `review_issues` + `review_verdict_present`; Brain (`DesktopFindingRisk`) decides approval. |
| 14 | High | Desktop rule: tests+lint required, build optional (`brain_exec.rs:924`) | **needs-owner-decision** | Recommended: Brain sends `CheckSpec.required`; Desktop reports per-check `CheckResultFact[]`; Brain evaluates gate. |
| 15 | High | Local autonomy dial checked before every Brain step (`brain_exec.rs:176`) | **needs-owner-decision** | Recommended: Keep local dial as the one agreed machine-safety exception (tighten-only), reporting `ActionOutcome`. |
| 16 | High | Local Orchestrator tool calls checked against local dial (`orc.rs:2387`) | **needs-owner-decision** | Recommended: Follows Row 15 (tighten-only local safety exception). |
| 17 | High | Unconfirmed checks turn start into proposal card (`orc.rs:2453`) | **moved** | Removed in Full mode; start goes to Brain with `ProjectCheckFacts`. |
| 19 | High | Local up-front readiness verdict blocking issue start (`intake.rs:983`) | **moved** | Brain computes readiness from issue + client facts. |
| 23 | High | Local hygiene "suggested fixes" approval (`repo_hygiene.rs:386`) | **moved** | Brain's `new-project` / `repo-hygiene` `approve` stage emits `AwaitHuman` (with `insist` for secrets). |
| 37 | Medium | Hardcoded "never auto-approve" on Brain requirements waits (`requirements/driver.rs:1456`) | **moved** | Brain sets `AwaitHumanDirective.allow_auto_answer` explicitly. |
| 39 | Medium | Issue closed only when Desktop completion check passes (`intake.rs:1363`) | **moved** | Brain emits `ExactCall::TrackerAction { action: "close_issue" }` after completion decision. |
| 40 | Medium | Refusing start unless every role has a ranked AI account (`engine.rs:2472`) | **moved** | Desktop reports `provider_offers` facts; Brain decides which roles a flow actually requires. |
| 41 | Medium | Desktop refuses requests outside 1..4,256 chars (`brain_exec.rs:2066`) | **moved** | Keep full request on device (`request_held_locally: true`), send scrubbed/clipped preview + `request_char_len`. |

---

### Group 4: Step Content & Step Ordering (Rows 32, 33, 34, 35, 36, 42, 44, 46, 47, 49)

- **Protocol changes:** `StepDirective.step_kind`, `StepDirective.narration`, `StepDirective.output_schema`, `ExactCall::VerifyGate.checks` (`CheckSpec[]`), atomic `ExactCall::GitAction` (`base_ref`, `allow_detached`), `StepReceipt.unsupported_tools`, `RunSummary.assumption_reason`.
- **Moves to Brain (Elsa):**
  - Brain owns check specifications (`CheckSpec`), atomic delivery sequencing (`push` → `open_pull_request` → `merge` as separate steps), review invalidation after repair, base branch selection (`base_ref`), detached-HEAD handling, reviewer output format instructions inside `compiled_brief`, narration text, and assumption-reason labeling.
  - Brain accepts arbitrary child `workflow_id`s in `SpawnSubWorkflows`; Desktop drives any child workflow generically via `RemoteRunDriver`.
- **Desktop keeps as fact-reporting:** Advertising `supported_tools` (the concrete host tool registry) and refusing to invoke non-existent tools with `unsupported_tools` fact (Row 35); reporting git refs (`default_branch_present`, `head_detached`); passing `compiled_brief` verbatim without mutation.

| Row | Sev | Current Desktop Decision | Status | Target Design |
|---|---|---|---|---|
| 32 | Medium | Fixed check-name → command table (`brain_exec.rs:784`) | **moved** | Desktop resolves discovered/confirmed checks by `CheckSpec` from Brain; no hardcoded fallback table. |
| 33 | Medium | Expanding `open_pull_request` into push + PR + local merge (`brain_exec.rs:1178`) | **moved** | Brain emits one atomic `GitAction` per step (`push`, `open_pull_request`, `merge`). |
| 34 | Medium | Clearing local `delivery.approved` on any failed step (`brain_exec.rs:1457`) | **moved** | Brain's Elsa state machine routes failed/revised work back through `review`. |
| 35 | Medium | Fixed role→tool table blocking unknown tools (`brain_exec.rs:1517`) | **kept-as-fact** | Desktop advertises `supported_tools` in `ClientStartFacts` and reports `unsupported_tools` if requested; Brain owns role→tool mapping. |
| 36 | Medium | Branching behavior on `stage_id` strings `sync`, `clarify`, triage (`brain_exec.rs:1417`) | **moved** | Desktop dispatches strictly on `StepDirective.step_kind` and `ExactCall` variants, never `stage_id` string matching. |
| 42 | Medium | Desktop picks checkout base ref & refuses detached HEAD (`engine.rs:7425`) | **moved** | Desktop reports git facts; Brain sends `GitAction.base_ref` and `allow_detached` (or asks user). |
| 44 | Medium | Accepting only `desktop-coding` children & local depth cap (`brain_exec.rs:1390`) | **moved** | `RemoteRunDriver` executes any child `workflow_id` generically; depth enforced by Brain (wire bound preserved). |
| 46 | Low | Appending JSON output instructions to reviewer brief (`brain_exec.rs:388`) | **moved** | Brain includes full format instructions in `compiled_brief` + `output_schema`; Desktop passes verbatim. |
| 47 | Low | Hardcoded chat note when `awaiting_human` (`engine.rs:7190`) | **moved** | Orchestrator renders `NarrationCue` from Brain directives and waits. |
| 49 | Low | Local round count labeling requirements doc "on assumptions" (`requirements/driver.rs:1382`) | **moved** | Desktop renders `RunSummary.assumed` and `RunSummary.assumption_reason` from Brain. |

---

### Group 5: Retries, Timeouts, Polling & Concurrency (Rows 24–31, 38, 45)

- **Protocol changes:** `StepDirective.timeout_ms`, `StepDirective.poll_interval_ms`, `StepDirective.retry_policy` (`max_retries`, `backoff_base_ms`, `backoff_max_ms`, `max_turn_resumes`), `AwaitHumanDirective.expires_at_ms` (honoured) + `poll_interval_ms`, `StepReceipt.timed_out` / `interrupted` / `attempts_used`, `ClientStartFacts.active_runs_*`.
- **Moves to Brain (Elsa):**
  - Brain sets per-step `max_retries`, `max_turn_resumes`, `timeout_ms`, and `poll_interval_ms`, and evaluates `timed_out`/`interrupted` receipts to decide retry vs repair vs escalate.
  - Brain enforces per-project / per-seat concurrency limits and issue queue ordering using its authoritative active-runs index (`POST /v1/workflows/active` store).
  - Desktop removes the 250 ms `drive_cloud` polling wrapper and removes synthetic `"expired"` status remapping (Row 26).
  - **Uncapped auto-restart (Row 24) — `needs-owner-decision`:** Desktop never auto-restarts failed/halted runs; recovery cap for `BRAIN.UNKNOWN_INSTANCE` requires owner decision (recommended: cap at 1 automatic re-attach/resume, then narrate & ask user). (See Open Decision #3.)
- **Desktop keeps as fact-reporting:**
  - Propagating user-initiated Stop / app teardown directly to `POST /v1/workflows/cancel` (Row 25).
  - Bounded HTTP transport retry when Brain itself is unreachable (`503`/network/429), honouring `ApiErrorBody.retry_after_ms` when present (Row 29).

| Row | Sev | Current Desktop Decision | Status | Target Design |
|---|---|---|---|---|
| 24 | Medium | Infinite auto-restart of unfinished/expired runs with 1s→300s backoff (`engine.rs:7206`) | **needs-owner-decision** | Never auto-restart failed/halted runs; cap `UNKNOWN_INSTANCE` recovery per owner choice (recommended: 1, then ask user). |
| 25 | Medium | Cancelling Brain run when local workflow row inactive (`engine.rs:7163`) | **kept-as-fact** | Local wrapper row removed; user Stop/teardown directly calls `POST /v1/workflows/cancel`. |
| 26 | Medium | Mapping unknown status / `UNKNOWN_INSTANCE` to `"expired"` (`brain_exec.rs:2164`) | **moved** | Surface Brain's `ErrorCode` / `HaltCode` verbatim; apply only Row 24's bounded recovery policy. |
| 27 | Medium | Ignoring `AwaitHumanDirective.expires_at_ms` (`driver.rs:1108`) | **moved** | Honour `expires_at_ms` (`0` = explicit no deadline; non-zero = countdown + expiry poll). |
| 28 | Medium | Ignoring `StepDirective.max_retries` (`protocol.rs:321`) | **moved** | Driver honours `retry_policy.max_retries` (falling back to `max_retries`) and reports `attempts_used`. |
| 29 | Medium | Transient Brain HTTP retry (3 attempts, 250ms→5s) & 15s wait poll (`driver.rs:322`) | **kept-as-fact** | Keep bounded transport retry when Brain is unreachable (honouring `retry_after_ms`); wait poll uses Brain's `poll_interval_ms`. |
| 30 | Medium | Hardcoded 15-min `CHECK_TIMEOUT` (`brain_exec.rs:95`) | **moved** | Enforce `StepDirective.timeout_ms` / `CheckSpec.timeout_ms`; report `timed_out: true`. |
| 31 | Medium | Hardcoded 10-min test timeout & max 2 turn resumes (`service.rs:86`, `devruns/driver.rs:499`) | **moved** | Enforce Brain's `timeout_ms` and `retry_policy.max_turn_resumes`; report `interrupted` / `timed_out`. |
| 38 | Medium | Max 2 issue runs/project, 4 total, oldest-first (`intake.rs:443`) | **moved** | Brain enforces concurrency limits & issue priority across the seat's active runs. |
| 45 | Low | 250 ms polling loop in `drive_cloud` (`engine.rs:7199`) | **moved** | Remove wrapper polling loop; `RemoteRunDriver` advances directly on `next-step` and Brain `poll_interval_ms`. |

---

## 4. Narration, Stop, Intervene, and Insist-Never-Force Mechanics

```mermaid
sequenceDiagram
    participant U as User (Chat / UI / CLI)
    participant O as Orchestrator (tammad)
    participant D as RemoteRunDriver
    participant B as Brain (Gateway + Elsa)

    U->>O: Add project / send request
    O->>B: POST /v1/triggers/fire (or /v1/workflows/start workflow_id="auto")
    B-->>O: StartRunResponse { run_id, directive { narration, step_kind, ... } }
    O-->>U: Chat narration: "Starting New project check..." (ORC.MESSAGE.APPENDED)

    loop Each StepDirective
        O-->>U: Chat narration: directive.narration.message
        D->>D: Execute ExactCall locally (respecting timeout_ms, CancellationToken)
        alt User clicks Stop or says "stop"
            U->>O: Stop
            O->>D: cancel_token.cancel() (abort local turn/process)
            D->>B: POST /v1/workflows/cancel
            B-->>D: Decision::Halt(Cancelled)
            O-->>U: Chat narration: clean stop summary (work preserved)
        else User intervenes mid-run
            U->>O: "Skip AGENTS.md, only check secrets"
            O-->>U: "Passing your instruction to the active flow..."
            O->>D: signal_intervene(instruction)
            D->>B: POST /v1/workflows/intervene { run_token, kind, instruction }
            B-->>D: InterveneResponse { decision, narration }
            O-->>U: Chat narration: updated direction
        else Step completes normally
            D->>B: POST /v1/workflows/next-step { receipt (facts only) }
            B-->>D: NextStepResponse { decision }
        end
    end

    opt Brain returns AwaitHuman with insistence (e.g. tracked secret)
        B-->>D: Decision::AwaitHuman { question, options, insistence (max_pushbacks=1) }
        O-->>U: Show explanation + risk + Recommended action
        U->>O: Decline (1st time)
        O-->>U: Push back once: insistence.pushback_prompt ("Fix now" vs "Yes, skip anyway")
        U->>O: Confirm skip (2nd time)
        D->>B: POST /v1/workflows/respond { choice: "decline", insist_acknowledged: true }
        B-->>D: Next directive (records insist.acknowledged event, never forces)
    end
```

### 4.1 Narration Event Stream in Desktop

- Desktop emits `ORC.MESSAGE.APPENDED` with `kind: "brain.narration"` and structured payload `{ runId, workflowId, stepSeq, stageLabel, importance, text }`.
- Because `ORC.MESSAGE.APPENDED` is the existing canonical chat ledger in `tamma-workflows`, Desktop UI, Mobile companion, and CLI TUI all receive narration with zero separate transport.
- Narration text comes from Brain's `NarrationCue` (scrubbed/bounded by Desktop on receipt, never containing raw directives or internal IDs). Desktop appends only local factual counts (e.g., which local command string ran, which stays on-device and never goes to Brain).

### 4.2 Stop & Intervene Runtime Wiring

- **`BrainRunRegistry` (in `tammad`):** Maps `project_id` → active Full-mode `run_id`s, each holding a `CancellationToken` (for immediate local process/turn kill) and an `mpsc::Sender<UserIntervention>` (for live steering).
- **Stop:** Fires `CancellationToken`, kills active child PIDs in `AgentPidRegistry`, waits up to 2 s for teardown, calls `POST /v1/workflows/cancel`, and persists the stop narration.
- **Intervene:** When a user sends a chat message in a project with an active Full run, the Orchestrator classifies whether the message is a stop, a direct answer to an open `AwaitHuman` wait (routed to `/v1/workflows/respond`), an intervention on the active run (routed to `/v1/workflows/intervene`), or an unrelated question (answered directly without disturbing the run).
- **Elsa-side intervention:** `BrainCellBridgeService.InterveneAsync` acquires the advisory workflow lock (`BrainCellInstanceLocks`), delivers an `InterventionSignal` to the suspended `WaitForDesktopStepActivity` or `WaitForHumanResponseActivity` bookmark (or marks the active step superseded so the next directive incorporates the user's instruction), records `intervention.applied` in `RunEvent`s, and returns the updated `Decision`.

### 4.3 Insist-Never-Force State Machine

- Only Brain sets `AwaitHumanDirective.insistence` (never hardcoded in Desktop).
- `max_pushbacks` is capped at `1` in protocol validation (`tamma-brain-protocol` + `tamma-brain-client`).
- Desktop tracks `pushbacks_shown: u8` per `wait_id` in `HumanWaits` (memory only).
  - Decline #1 with `pushbacks_shown < max_pushbacks`: Desktop increments `pushbacks_shown` and renders `insistence.pushback_prompt` with explicit safe vs confirm-skip options. No round-trip to Brain yet.
  - Decline #2 (or `Approve` on either turn): Desktop sends `POST /v1/workflows/respond` with `insist_acknowledged: Some(true)` (on decline) and clears the wait. Brain records `insist.acknowledged` and advances—never re-asking the same wait.

---

## 5. The `new-project` Brain / Elsa Workflow Definition

Registered in `Tamma.ElsaServer/BrainCell/BrainCellBridgeService.cs` under `RootWorkflows["new-project"] = DesktopNewProjectWorkflow.WorkflowDefinitionId`, backed by pure deterministic rules in `DesktopNewProjectPolicy.cs` (matching the existing pattern of `DesktopCyclePolicy.cs` and `RepoGitPolicy.cs`).

```mermaid
flowchart TD
    START(["Trigger: project_added"]) --> PROBE["1. probe (ExactCall::ProjectProbe)"]
    PROBE --> EMPTY{"project_type == empty?"}

    EMPTY -- Yes --> ASK_EMPTY["AwaitHuman: Init git / scaffold / skip?"]
    ASK_EMPTY -- init_git --> GIT_INIT_E["GitAction: init_repo"]
    GIT_INIT_E --> REPORT
    ASK_EMPTY -- skip --> REPORT

    EMPTY -- No --> IS_GIT{"is_git_repo?"}
    IS_GIT -- No --> ASK_GIT["AwaitHuman: Initialize git or continue without git?"]
    ASK_GIT -- init_git --> GIT_INIT["GitAction: init_repo"]
    GIT_INIT --> AGENT_INST
    ASK_GIT -- continue_no_git --> AGENT_INST

    IS_GIT -- Yes --> HAS_REM{"has_remote?"}
    HAS_REM -- No --> NOTE_REM["Narrate: local-only git (no remote yet)"]
    NOTE_REM --> AGENT_INST
    HAS_REM -- Yes --> AGENT_INST

    AGENT_INST{"has_agent_instructions?"}
    AGENT_INST -- Yes --> PROJ_KIND
    AGENT_INST -- No --> ASK_INST["AwaitHuman: Draft starter AGENTS.md or skip?"]
    ASK_INST -- draft --> GEN_INST["ProviderTurn: ComposeInstructions"]
    GEN_INST --> PROJ_KIND
    ASK_INST -- skip --> PROJ_KIND

    PROJ_KIND{"code_single or code_monorepo?"}
    PROJ_KIND -- "No (docs/config)" --> HYG_GATE
    PROJ_KIND -- Yes --> CHK_EVAL{"Check facts (Rule 4)"}
    CHK_EVAL -- "confirmed OR (unambiguous & within_dial & pin_intact)" --> CHK_AUTO["Narrate: auto-selected test/lint command"]
    CHK_AUTO --> HYG_GATE
    CHK_EVAL -- "missing OR ambiguous OR below_dial OR pin_changed" --> ASK_CHK["AwaitHuman: Confirm/enter/skip test command"]
    ASK_CHK --> HYG_GATE

    HYG_GATE{"is_git_repo?"}
    HYG_GATE -- No --> REPORT
    HYG_GATE -- Yes --> HYG_SCAN["repo-hygiene step: HygieneAction(Scan)"]
    HYG_SCAN --> HYG_RES{"Hygiene outcome"}
    HYG_RES -- clean --> SCHED_STEP
    HYG_RES -- "secret-staged or secret-tracked" --> HYG_INSIST["AwaitHuman (INSIST, max_pushbacks=1): Untrack/ignore & rotate warning"]
    HYG_INSIST -- fix --> HYG_APPLY["HygieneAction(Apply)"]
    HYG_INSIST -- "decline (ack)" --> SCHED_STEP
    HYG_RES -- gaps-found --> HYG_PROP["HygieneAction(Propose) -> approve (dial) -> HygieneAction(Apply)"]
    HYG_PROP --> SCHED_STEP
    HYG_APPLY --> SCHED_STEP

    SCHED_STEP["Register/offer weekly repo-hygiene schedule in Elsa"] --> REPORT["report: Narrate onboarding summary"]
    REPORT --> DONE(["Complete"])
```

### Step-by-Step Contract Summary

| Stage ID | `StepKind` | `ExactCall` | Receipt Facts Returned |
|---|---|---|---|
| `probe` | `ProjectProbe` | `ProjectProbe([GitStatus, GitRemote, ProjectType, AgentInstructions, CheckDiscovery])` | `project_facts`, `check_facts` |
| `git_init` | `GitAction` | `GitAction { action_key: "init_repo" }` | `status`, `project_facts` |
| `agent_instructions` | `ComposeInstructions` | `ProviderTurn { role: Planner, allowed_tools: ["fs.read", "fs.write"], ... }` | `status`, `documents` (digest only) |
| `check_select` | *(Wait only when needed)* | `AwaitHuman(Question)` | `RespondRequest { choice, answer }` (command stored locally by Desktop; closed status sent to Brain) |
| `hygiene_scan` | `HygieneAction` | `HygieneAction { action: Scan }` | `hygiene: HygieneReceipt` (counts + closed outcome only; zero paths) |
| `hygiene_propose` | `HygieneAction` | `HygieneAction { action: Propose }` | `hygiene: HygieneReceipt` |
| `hygiene_apply` | `HygieneAction` | `HygieneAction { action: Apply }` | `hygiene: HygieneReceipt` |
| `report` | *(Terminal summary)* | `Decision::Complete(RunSummary { narration })` | — |

---

## 6. Cross-Repo Rollout Order & Compatibility

Because the wire contract spans three repositories, changes land in strict dependency order with zero downtime for existing v1/v2 clients and Lite seats:

1. **Phase 1 (`Tam-ma/tamma-brain`):** Add v3 DTOs, `/v1/triggers/fire`, `/v1/triggers/pending`, and `/v1/workflows/intervene` passthrough routes + JSON schemas in `tamma-brain-protocol` and `tamma-brain-server`. All new fields are optional (`#[serde(default)]`); v1/v2 clients and `tamma-brain-lite` see zero breaking changes.
2. **Phase 2 (`Tam-ma/tamma` — `apps/tamma-elsa`):** Add C# DTO mirrors in `BrainCellDtos.cs`, map new `/internal/brain/v1/*` endpoints in `BrainCellEndpoints.cs`, implement `DesktopWorkWorkflow`, `DesktopNewProjectWorkflow`, `BrainCellWorkflowRouter`, `BrainCellTriggerService`, `InterveneAsync`, and fact-based gate/check/review evaluators.
3. **Phase 3 (`Tam-ma/tamma-desktop`):** Mirror v3 DTOs in `crates/tamma-brain-client/src/protocol.rs`, negotiate `PROTOCOL_VERSION_V3` + capabilities on Full-mode runs, wire Orchestrator narration / Stop / Intervene / Insist-Never-Force, switch `project.add` to trigger Brain `new-project`, remove `always_escalate: true` on `test_command.rs`, and remove all 38 `moved` hardcoded flow decisions in Full mode.

---

## 7. Open Owner Decisions (For Lawh Approval Before Code)

The following decisions are unresolved and marked `needs-owner-decision` in Section 3. Implementation of Stories D13-5, D13-6, and D13-7 depends on these rulings:

1. **Local autonomy dial (Audit Rows 15–16):** Does the local autonomy dial + Action Catalog stay in Desktop as the **one agreed machine-level safety exception** (tighten-only: Desktop can still ask/deny when an action exceeds the user's dial, reporting `ActionOutcome` to Brain), OR should Desktop send its dial/policy to Brain so Brain computes ask-or-run for every step?
   - **Recommended:** Keep the local dial in Desktop as the one agreed machine-safety exception (tighten-only).
2. **Completion check (Row 10) and delivery gates (Rows 11–14):** Should Desktop measure facts (`DoneCheckFact[]`, `PreMergeFacts`, `review_issues`, `CheckResultFact[]`) and let Brain make the sole `Complete` / deliver / approve verdict, OR should Desktop retain a local safety veto that can downgrade Brain's `Complete` to `not_done` or block delivery?
   - **Recommended:** Move verdicts to Brain with Desktop reporting facts (retaining only the non-negotiable local secret-push refusal from `REPO-HYGIENE-CONTRACT.md`).
3. **Auto-restart cap on lost Brain instances (Audit Row 24):** Today Desktop restarts unfinished/expired Brain runs forever (1 s → 300 s backoff). What should the cap be?
   - **Recommended:** 0 auto-restarts on failed/halted runs; cap automatic re-attach/resume on `BRAIN.UNKNOWN_INSTANCE` at **1**, then narrate and ask the user.
4. **Weekly `repo-hygiene` schedule activation in `new-project` (Audit Row 22):** When `new-project` finishes onboarding a git repository, should Brain automatically enable the weekly `repo-hygiene` schedule (and narrate it), or ask the user to opt in?
   - **Recommended:** Enable automatically for git repositories on Brain's `TenantScheduledTriggerService` and narrate it in the summary (with one-click pause/disable in chat or settings).
