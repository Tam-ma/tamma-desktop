# Full Mode: Brain-Driven Flows — Architecture

**Status:** Ready for implementation (Owner choices #1 and #2 decided in Lawh on 2026-12-17)  
**Date:** 2026-12-17  
**Repos:**
- Desktop: `Tam-ma/tamma-desktop` (`crates/tamma-brain-client`, `crates/tammad`, `crates/tamma-workflows`, `crates/tamma-decide`, `apps/desktop`)
- Gateway & Protocol: `Tam-ma/tamma-brain` (`crates/tamma-brain-protocol`, `crates/tamma-brain-core`, `crates/tamma-brain-server`, `crates/tamma-brain-router`)
- Brain / Elsa Cells: `Tam-ma/tamma` (`apps/tamma-elsa/src/Tamma.ElsaServer/BrainCell`, `Workflows`, `Endpoints`, `Program.cs`)

**Companion docs:** [Product Spec](../spec/FULL-MODE-BRAIN-DRIVEN.md) · [Epic D14 Stories](../stories/epic-D14/README.md) · [Repo Hygiene Contract](../spec/REPO-HYGIENE-CONTRACT.md)

---

## 1. System Topology and Core Invariants

In Full mode (`Engine::Full`), all workflow control lives in the **Elsa Brain Cell**, mediated by the stateless **TammaBrain Gateway**. **Desktop** is a fact-measuring, directive-executing, chat-narrating runtime that enforces execution-safety limits (sandbox confinement, secret-push refusal) and reports refusals as receipt facts—never making flow decisions.

```mermaid
flowchart LR
    subgraph Desktop["Desktop (tammad + tamma-workflows + tamma-brain-client)"]
        UI["Chat / UI / CLI (projection.ts)"]
        ORC["Orchestrator (Narration, Stop, Intervene, Triggers, Follow-Up)"]
        DRV["RemoteRunDriver (v3 Step Loop + Transport Retry Only)"]
        EXEC["DaemonExecutor (Facts, Probes, Tools, Git, Pinned Checks)"]
        SAFE["Execution Safety (Sandbox Confinement, Pin Integrity, Secret-Push Block)"]
        DCB["DCB Event Store + flow_interruptions"]
        UI <--> ORC
        ORC <--> DRV
        ORC <--> DCB
        DRV <--> EXEC
        EXEC -. "confinement / pin / secret safety" .-> SAFE
    end

    subgraph Gateway["TammaBrain Gateway (tamma-brain-server + tamma-brain-core)"]
        API["Seat API /v1/workflows/* & /v1/triggers/*"]
        SEAL["AEAD RunClaims (v5 ext: FLAG_EXT_PROTOCOL_V3 + wait privacy + resolved workflow_id) + DPoP + HMAC"]
        MAP["Internal-to-Public DTO Mapper & Directive Reconstructor"]
        API <--> SEAL
        SEAL <--> MAP
    end

    subgraph Elsa["Brain / Elsa Desktop Cell (Tamma.ElsaServer)"]
        EP["/internal/brain/v1/* (BrainCellEndpoints)"]
        BR["BrainCellBridgeService (v1/v2/v3 + Auto Router)"]
        WF["Elsa Workflows (desktop-work, new-project, desktop-issue-cycle, desktop-coding, desktop-debug, desktop-triage, repo-hygiene)"]
        TRIG["BrainCellTriggerService (Pull-Triggered Hygiene + Queued Work)"]
        EP <--> BR
        BR <--> WF
        TRIG --> BR
    end

    DRV -- "DPoP + scrubbed/closed facts" --> API
    MAP -- "HMAC-signed internal DTOs" --> EP
```

### Non-Negotiable Invariants

1. **Zero source code on the wire:** `IssueContext`, `RespondRequest.answer`, and `InterveneRequest.instruction` go through `crate::scrub`. All fact structs (`ProjectFacts`, `ProjectCheckFacts`, `CheckResultFact`, `DoneCheckFact`, `PreMergeFacts`, `OpenInterruptionRef`) carry **only** closed enums, booleans, counts, timestamps, or SHA-256 digests—never file paths, filenames, shell commands, diffs, or secrets.
2. **RAM-only directives:** `StepDirective` remains volatile (moved into the executor task and dropped before building the receipt; `Debug` redacted).
3. **Capability-gated v3 rollout:** Desktop negotiates `PROTOCOL_VERSION_V3 = "v3"` and advertises `capabilities::FULL_V3` only behind an explicit rollout capability gate (matching server-side `BrainCellOptions.EnableFullV3`) until both the Desktop executor and Elsa policies are complete. `Engine::Lite` and v1/v2 clients remain unaffected.
4. **Strict separation of transport retry vs. workflow retry/recovery:** Desktop retries only transient HTTP/network failures when Brain is unreachable (Row 29). Step retries, interrupted-turn resumes, and lost-instance recovery belong exclusively to Brain (or explicit user restart)—Desktop never starts a new Brain run on its own.
5. **Single Brain run per user intent:** No Desktop wrapper row chaining two separate Brain runs (`requirements` → `issue-cycle`). One root Brain run (`desktop-work`) owns the full lifecycle.

---

## 2. Protocol v3 Plumbing and Wire Changes

All wire DTOs mirror identically across `crates/tamma-brain-client/src/protocol.rs` (Desktop), `crates/tamma-brain-protocol/src/v1.rs` + `schemas/v1/` (Gateway), and `apps/tamma-elsa/src/Tamma.ElsaServer/BrainCell/BrainCellDtos.cs` (Elsa).

### 2.1 End-to-End Protocol v3 Plumbing (Beyond DTO Passthrough)

Adding v3 requires coordinated changes across five non-DTO seams in the existing codebase:

1. **Gateway token claims (`tamma-brain-core/src/token.rs:25-65, 370-535`):**
   - `RunClaims.flags` is a `u8` with all 8 bits already allocated (`FLAG_TERMINAL` through `FLAG_WAIT_EXPIRED`, `token.rs:46-60`, serialized as `u8` at lines 389 and 507). Do **not** overload `flags: u8`.
   - Follow `token.rs`'s existing plaintext-version extension pattern (`PLAINTEXT_VERSION_V1..V4` at lines 34-37) by adding **`PLAINTEXT_VERSION_V5: u8 = 5`** while keeping v1..v4 decoders intact for zero-downtime rolling deploys:
     - Tokens are sealed as `PLAINTEXT_VERSION_V5` only when v3 protocol or extended wait-privacy fields are set (ordinary v1/v2 tokens continue sealing as v2/v3/v4).
     - The v5 trailing extension appends: `total_steps: u32` + `flags_ext: u16`, where:
       - `FLAG_EXT_PROTOCOL_V3: u16 = 0x0001` — Protocol v3 negotiated for this run.
       - `FLAG_EXT_WAIT_ANSWER_STAYS_LOCAL: u16 = 0x0002` — Active `AwaitHuman` wait must keep raw answer text on Desktop (set when sealing `FLAG_AWAITING_HUMAN` with `answer_stays_local == true`, cleared when leaving the wait).
       - `FLAG_EXT_FULL_V3_CAP: u16 = 0x0004` — Client advertised `capabilities::FULL_V3`.
     - Add `flags_ext: u16` (default `0` for decoded v1..v4 tokens) to `RunClaims`, plus `is_v3()`, `is_v2_or_higher()`, `wait_answer_stays_local()`, and updated `protocol_version()` returning `"v3"` / `"v2"` / `"v1"`.
   - Preserve `FLAG_EXT_PROTOCOL_V3` (and `FLAG_EXT_FULL_V3_CAP`) on every re-sealed `RunClaims` across `NextStep`, `AwaitHuman`, `Respond`, `Intervene`, and `SpawnSubWorkflows` child tokens so neither waits nor child runs ever downgrade to v2/v1.
2. **Gateway negotiation & resolved workflow identity (`tamma-brain-server/src/backend.rs:1393-1465`):**
   - Accept `Some(PROTOCOL_VERSION_V3)` alongside `"v1"` and `"v2"` (and `x-tamma-protocol-version: v3`). Allow `run_context` on both `v2` and `v3`. Require `v3` + `capabilities::FULL_V3` for `workflow_id: "auto"` and v3-only roots (`desktop-work`, `new-project`).
   - **Resolved `workflow_id` persistence:** `InternalCellDirectiveResponse` and `StartRunResponse` add `workflow_id: String` (the resolved concrete workflow ID returned by Elsa, never `"auto"`). Gateway validates `is_valid_id(&resp.workflow_id) && resp.workflow_id != "auto"`, seals `claims.workflow_id = resp.workflow_id.clone()` into `RunClaims` (replacing `req.workflow_id.clone()` at `backend.rs:1445-1461`), and echoes it in `StartRunResponse.workflow_id`.
   - Desktop (`crates/tamma-brain-client/src/driver.rs:671`) persists `resp.workflow_id` (falling back to `req.workflow_id` only for v1/v2 responses where the field is omitted).
3. **Preflight `AwaitHuman` on start (`backend.rs:1443`):**
   - Today `backend.rs:1443` fails unless `InternalCellDecision::Execute(step)` is returned at start.
   - In v3, `StartRunResponse` carries `decision: Option<Decision>` alongside optional `directive: Option<StepDirective>` (v1/v2 always populate `directive: Some(step)` and omit `decision`; v3 populates `decision: Some(...)` and also populates `directive: Some(step)` when `decision` is `Execute(step)`).
   - When Elsa's preflight needs user input before step 1 (e.g., missing/ambiguous test command or missing required provider account), Elsa returns `InternalCellDecision::AwaitHuman(wait)`. Gateway seals `FLAG_AWAITING_HUMAN` + `FLAG_EXT_PROTOCOL_V3` (+ `FLAG_EXT_WAIT_ANSWER_STAYS_LOCAL` if set) + `pending_wait` into v5 `RunClaims` and returns `StartRunResponse { decision: Some(Decision::AwaitHuman(wait)), directive: None, ... }`. Desktop's `RemoteRunDriver` enters its normal wait handler immediately with zero dummy step round-trip.
4. **Internal-to-public DTO mapping & directive reconstruction (`backend.rs:989+`):**
   - Extend `InternalStep` → `DirectiveParts` → `finalize_directive()` → `StepDirective` so every new v3 field (`step_kind`, `narration`, `timeout_ms`, `poll_interval_ms`, `retry_policy`, `approval_policy`, `output_schema`, extended `ExactCall` variants) is validated, sanitized, mapped to the public DTO, and included in `directive_hash`.
   - Extend `InternalAwaitHuman` → `AwaitHumanDirective` (`allow_auto_answer`, `answer_stays_local`, `insistence`, `narration`, `poll_interval_ms`), `InternalHaltReason` → `HaltReason` (`remaining_stages`), `InternalCompleteBody` → `RunSummary` (`assumption_reason`, `narration`), and `InternalCellDirectiveResponse` → `NextStepResponse` (`remaining_stages`, `skipped_stage`, `narration`).
5. **Desktop client validation (`crates/tamma-brain-client/src/client.rs:827`) & Elsa version handling across bridge AND policies:**
   - Desktop `client.rs:827`: accept `Some(PROTOCOL_VERSION_V2 | PROTOCOL_VERSION_V3)` whenever `run_context` is present, and accept `"v3"` in response `protocol_version` checks.
   - Elsa shared version helper (`BrainCellProtocolVersion`): add `Normalize(string?)` preserving `"v1" | "v2" | "v3"`, plus `IsAtLeastV2(string?)` and `IsAtLeastV3(string?)`. Update **all** sites that currently downgrade non-`"v2"` to `"v1"`:
     - `BrainCellBridgeService.cs:232-265`
     - `DesktopCyclePolicy.cs:283` (`Initial`) and `DesktopCycleState.IsV2` → `IsAtLeastV2` (plus `IsV3`)
     - `DesktopCodingPolicy.cs:358` (`Initial`) and `DesktopCodingState.IsV2` → `IsAtLeastV2` (plus `IsV3`)
     - `DesktopTriagePolicy.cs:117` (`Initial`) and `DesktopTriageState.IsV2` → `IsAtLeastV2` (plus `IsV3`)
     - `DesktopRequirementsPolicy`, `DesktopDebugPolicy`, and `RepoGitPolicy` (any `protocolVersion` or `IsV2` checks)
     so `"v3"` preserves every v2 capability (waits, delivery stages, `not_delivered`, `wait_expired`) without silent downgrade to `"v1"`.

### 2.2 Receipt Validation & Answer Privacy for Unified `desktop-work`

Because `tamma-brain-protocol/src/triage.rs:145-179` checks receipt fields and answer privacy by `claims.workflow_id`:
- Add `DESKTOP_WORK_WORKFLOW_ID = "desktop-work"` and `NEW_PROJECT_WORKFLOW_ID = "new-project"` to `tamma-brain-protocol/src/triage.rs`.
- **Phase-scoped receipt validation:** For `desktop-work`, `check_requirements`, `check_debug`, and `check_coding` allow the phase-specific receipt sub-object (`requirements`, `debug`, `coding`, `triage`) when `claims.workflow_id == "desktop-work"` AND the active `StepKind` / `stage_id` belongs to that phase (rejecting out-of-phase sub-objects fail-closed).
- **Answer privacy (`answers_stay_local`):** In `desktop-work`, `answers_stay_local` is governed by `InternalAwaitHuman.answer_stays_local: bool`, sealed into the v5 token's `FLAG_EXT_WAIT_ANSWER_STAYS_LOCAL` bit (`token.rs`). During requirements clarification, debug intake, and triage waits, raw answer text stays on Desktop and only the closed option `choice` (or fingerprint) crosses the gateway—preserving the exact privacy guarantee of standalone `desktop-requirements` / `desktop-debug` / `desktop-triage`.
- **Registered Elsa roots (no phantom workflows):** `bugfix-fast` and `parallel-feature` are **dropped** from Full mode (they are Lite reference-pack IDs, not registered in `BrainCellBridgeService.cs:130-162`). Full-mode Elsa roots are the existing 7 (`desktop-issue-cycle`, `desktop-triage`, `desktop-requirements`, `desktop-coding`, `desktop-debug`, `git-commit-push`, `repo-hygiene`) plus the 2 new v3 roots (`desktop-work`, `new-project`). Fast bugfixes route inside `desktop-work` to `desktop-debug` or `desktop-issue-cycle`; parallel features use `DesktopCycleState.FanOutWidth` (`SpawnSubWorkflows`) inside `desktop-issue-cycle`.

### 2.3 Version, Capabilities, and Routes (`protocol.rs`)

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
    /// Master activation flag for Full-mode v3 Brain-driven flows.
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

### 2.4 Triggers API (`/v1/triggers/fire` and `/v1/triggers/pending`)

Replaces hardcoded Desktop triggers, schedules, concurrency queues, and deduplication cooldowns (Audit Rows 21, 22, 38, 43).

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullSource {
    /// New commits arrived on the local branch while Desktop was running (user, IDE, or Tamma).
    LivePull,
    /// New commits arrived while Desktop was closed, detected on project open.
    OnProjectOpen,
}

/// Closed, fact-only summary of incoming commits from a pull (never paths, filenames, or diffs).
/// Required (`Some`) on `FireTriggerRequest` when `trigger == TriggerKind::RepoPulled`, and
/// forbidden (`None`) for every other `TriggerKind` (HTTP 400 on violation).
/// Note: intentionally does NOT derive `Default` so `PullSource` is always explicit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullFacts {
    pub source: PullSource,
    /// Number of incoming commits received on the local branch since last checked HEAD.
    pub commits_received: u32,
    /// Number of files added or modified across the incoming commit range.
    pub files_changed: u32,
    /// True when `.gitignore` or another ignore-config file changed in the range.
    pub ignore_files_changed: bool,
    /// True when any added/modified file matches `secret-paths.v1.json` or generated/local hygiene rules.
    pub hygiene_relevant_files_changed: bool,
    /// True when any newly tracked file was added in the incoming range.
    pub tracked_files_added: bool,
    /// Checkout-local monotonic counter incremented on each observed pull/HEAD advance
    /// (zero OIDs/paths); compared against any open `stopped_hygiene_seq` on this checkout.
    pub hygiene_seq: u64,
}

/// Note: derives `PartialEq` (not `Eq`) because `ClientStartFacts` contains `ProviderOffer`
/// whose `ModelOffer` carries floating-point cost weights (matching `OrcDecideRequest`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FireTriggerRequest {
    pub trigger: TriggerKind,
    pub run_context: RunContext,
    /// Present when claiming a promoted queued item from `/v1/triggers/pending`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_fire_id: Option<String>,
    /// Present when claiming promoted queued work (`TriggerKind::QueuedWorkReady`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_id: Option<String>,
    /// Required (`Some`) when `trigger == TriggerKind::RepoPulled`, and forbidden (`None`)
    /// for every other `TriggerKind` (Desktop, Gateway, and Elsa reject missing or extraneous
    /// `pull_facts` with validation error / HTTP 400). Closed pull facts only; zero paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_facts: Option<PullFacts>,
    /// Required non-empty idempotency key (UUIDv7; rejected with HTTP 400 if empty/missing).
    /// Transport retries (503/429/network errors) reuse the SAME `client_request_id` (replaying
    /// the cached `TriggerDecision`). A fresh evaluation after `Deferred.retry_after_ms` MUST
    /// generate a NEW `client_request_id` so it is evaluated anew rather than replaying `Deferred`.
    pub client_request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_facts: Option<ClientStartFacts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "body", rename_all = "snake_case")]
pub enum TriggerDecision {
    /// Brain started a workflow (e.g. `new-project`) and returns its start response.
    StartRun(StartRunResponse),
    /// An active run already exists for this (seat, project, workflow); attach narration to it.
    AttachExisting {
        run_id: String,
        workflow_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        narration: Option<NarrationCue>,
    },
    /// Accepted into Brain's server-side queue (e.g. concurrency limit reached, Row 38).
    Queued {
        queue_id: String,
        workflow_id: String,
        position: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        narration: Option<NarrationCue>,
    },
    /// Deferred by Brain (e.g. backoff/rate window); client retries only after `retry_after_ms`.
    Deferred {
        retry_after_ms: u64,
        reason_code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        narration: Option<NarrationCue>,
    },
    /// Brain decided not to start (e.g. cooldown active, already claimed, or project_removed).
    NoOp {
        reason_code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        narration: Option<NarrationCue>,
    },
}

/// Polling check for Brain-promoted pending work (e.g., queued issues whose concurrency slot freed).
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingTriggerKind {
    QueuedWork,
    /// Pending relevant pull(s) that arrived while an earlier hygiene/onboarding check was active.
    PullHygieneFollowUp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DueTrigger {
    pub kind: PendingTriggerKind,
    pub trigger_fire_id: String,
    pub project_id: String,
    pub workflow_id: String,
    /// Present (`Some`) iff `kind == PendingTriggerKind::QueuedWork` (matches `TriggerDecision::Queued.queue_id`);
    /// `None` for `PendingTriggerKind::PullHygieneFollowUp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_id: Option<String>,
    pub narration: NarrationCue,
}
```

### 2.5 `StartRunRequest`, `StartRunResponse`, and `ClientStartFacts`

```rust
/// Note: derives `PartialEq` (not `Eq`) because `ClientStartFacts` carries `ProviderOffer`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartRunRequest {
    /// `"auto"` lets Brain choose the workflow; any registered Elsa workflow ID is accepted.
    pub workflow_id: String,
    pub issue: IssueContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_context: Option<RunContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_facts: Option<ClientStartFacts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartRunResponse {
    pub protocol_version: String,
    pub run_id: String,
    /// Resolved concrete workflow ID (never `"auto"`). Sealed into `RunClaims` and persisted by Desktop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    pub pack_version: String,
    pub workflow_version: String,
    pub run_token: String,
    /// Populated on v1/v2 and on v3 when `decision` is `Execute`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directive: Option<StepDirective>,
    /// Populated on v3: allows `Execute`, preflight `AwaitHuman`, `Halt`, or `Complete` at start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<NarrationCue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerKind {
    Person,
    Agent,
    Unattended,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenInterruptionRef {
    pub workflow_id: String,
    pub stage_id: String,
    pub action: String, // "stopped" | "cancelled" | "skipped"
    pub occurred_at_ms: u64,
}

/// Derives `PartialEq` (not `Eq`) because `provider_offers` contains float cost weights.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientStartFacts {
    pub caller_kind: Option<CallerKind>,
    pub tutorial_completed: Option<bool>,
    /// Current local autonomy dial (strictly `0..=100`), reported as fact.
    /// Desktop, Gateway (`tamma-brain-protocol` / `tamma-brain-server`), and Elsa MUST
    /// explicitly validate `<= 100` and reject `101..=255` (validation error / HTTP 400);
    /// NEVER silently clamp.
    pub autonomy_dial: Option<u8>,
    pub request_held_locally: Option<bool>,
    pub request_char_len: Option<u32>,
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
```

### 2.6 `StepDirective`, `ExactCall`, and Narration Cues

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportanceLevel {
    #[default]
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
    /// Optional explanation of why this step matters (Important/Critical steps).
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
    pub max_turn_resumes: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepApprovalMode {
    /// Brain authorizes direct execution without asking (zero local dial check in Full mode;
    /// Desktop enforces only hard execution-safety limits: confinement, pin integrity, secret-push block).
    Auto,
    /// Brain requires human approval (emitted via `AwaitHuman` before execution).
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

// New optional fields on StepDirective (all #[serde(default)] for v1/v2 compat):
pub struct StepDirective {
    // ... existing fields ...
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
        /// Omitted = no turn limit, for a client that declares `optional_max_turns` (v3 does
        /// not imply it).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_turns: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    VerifyGate {
        gate_id: String,
        required_checks: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        checks: Vec<CheckSpec>,
    },
    GitAction {
        /// One atomic effect per call (`init_repo`, `create_worktree`, `sync`, `commit`,
        /// `push`, `open_pull_request`, `merge`). Desktop never expands one key into many.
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
    ProjectProbe {
        probes: Vec<ProjectProbeKind>,
    },
    HygieneAction {
        action: HygieneOp,
    },
    DoneFacts {
        checks: Vec<String>,
    },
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
    pub check_id: String,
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

### 2.7 `AwaitHumanDirective`, `RespondRequest`, `InterveneRequest`, and `HaltReason`

```rust
/// Brain-supplied risk/importance context shown on important waits.
/// Brain itself decides whether to send a follow-up insistence prompt if the user declines;
/// Desktop holds no local pushback counter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InsistenceContext {
    pub level: ImportanceLevel,
    /// Plain-English explanation of why this step matters.
    pub why: String,
    /// Concrete risk of skipping/declining.
    pub risk_summary: String,
    /// True when this wait is Brain's follow-up insistence prompt after an earlier decline.
    #[serde(default)]
    pub is_follow_up: bool,
}

// Additions to AwaitHumanDirective:
pub struct AwaitHumanDirective {
    // ... existing fields ...
    /// `0` means explicitly no deadline; non-zero is honoured by Desktop (Row 27).
    pub expires_at_ms: u64,
    #[serde(default)]
    pub allow_auto_answer: bool,
    /// When true, Desktop keeps free-text answers local and sends only `choice` (unified privacy).
    #[serde(default)]
    pub answer_stays_local: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insistence: Option<InsistenceContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<NarrationCue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageRef {
    pub stage_id: String,
    pub label: String,
}

// Additions to `NextStepResponse` (returned by both `/v1/workflows/next-step` and
// `/v1/workflows/respond`, `tamma-brain-protocol/src/v1.rs:697-704`):
//   #[serde(default, skip_serializing_if = "Vec::is_empty")]
//   pub remaining_stages: Vec<StageRef>,
//   #[serde(default, skip_serializing_if = "Option::is_none")]
//   pub skipped_stage: Option<StageRef>,
//   #[serde(default, skip_serializing_if = "Option::is_none")]
//   pub narration: Option<NarrationCue>,
// Carrying `remaining_stages` and `skipped_stage` on `NextStepResponse` ensures declining a
// wait via `/v1/workflows/respond` gives Desktop the exact facts needed to record
// `FLOW.INTERRUPTION.RECORDED` (`action: "skipped", scope: "step"`).

// Addition to CancelRunRequest (`POST /v1/workflows/cancel`):
//   #[serde(default, skip_serializing_if = "Option::is_none")]
//   pub stopped_hygiene_seq: Option<u64>,

// Addition to HaltReason:
//   #[serde(default, skip_serializing_if = "Vec::is_empty")]
//   pub remaining_stages: Vec<StageRef>,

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
    #[serde(serialize_with = "scrub_required_answer")]
    pub instruction: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_request_id: Option<String>,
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
```

### 2.8 Fact-Reporting Receipt Extensions (`StepReceipt` & `RunSummary`)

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instruction_kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
}

/// Pure command-selection & pin facts (separated from dial authorization; see §2.9).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCheckFacts {
    pub has_confirmed_test: bool,
    pub test_candidate_count: u8,
    pub test_unambiguous: bool,
    /// True when the discovered candidate is base-commit-pinned and recognized as a safe test runner.
    pub test_pin_eligible: bool,
    pub has_confirmed_lint: bool,
    pub lint_candidate_count: u8,
    pub lint_unambiguous: bool,
    pub lint_pin_eligible: bool,
    pub pin_intact: bool,
}

/// Closed factual reviewer verdict parsed from the reviewer's reply (`brain_exec.rs:1757`).
/// Preserves `NeedsDiscussion` distinctly from `ChangesRequested` (`brain_exec.rs:1753`:
/// `needs-discussion` is a stop rule for human discussion, never an approval).
/// Desktop reports this enum + `review_issues`; Brain decides approval/routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approved,
    ChangesRequested,
    NeedsDiscussion,
    Rejected,
    Unclear,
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
    pub gate_id: String,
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
    /// Optional top-level hygiene fields added to Desktop's `StepReceipt` (`protocol.rs:636-678`,
    /// mirroring `tamma-brain-protocol` and `BrainCellDtos.cs`), populated **only** for standalone
    /// `repo-hygiene` / `git-commit-push` receipts (omitted on `new-project` and all other flows).
    /// All five counts (`counts.secret`, `counts.generated`, `counts.local`, `rules_added`,
    /// `files_untracked`) use `u32` and are validated against `MAX_HYGIENE_COUNT = 100_000`
    /// (matching TammaBrain `HygieneCount`, `repo_hygiene.rs:157`) before serialization; any
    /// value above the bound records `"hygiene.count_out_of_range"` locally only (never on the
    /// wire) and fails closed with a plain `ReceiptStatus::Failed` receipt carrying no `notes`
    /// and no hygiene fields (never silently clamped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<HygieneCounts>, // secret/generated/local: u32, each <= MAX_HYGIENE_COUNT (100_000)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_untracked: Option<u32>,
    /// Nested hygiene receipt for `new-project` hygiene stages (`hygiene_scan`, `hygiene_propose`,
    /// `hygiene_apply`). Top-level hygiene fields remain exclusive to standalone `repo-hygiene` /
    /// `git-commit-push` (`repo_hygiene.rs:314-319`); `new-project` leaves top-level hygiene fields
    /// unset and sends `hygiene: Some(HygieneReceipt)` with `run_id` normalized to a bare 36-char
    /// UUIDv7 (stripping any `wf-` prefix before serialization to satisfy `RepoRunId`) and all five
    /// `u32` counts validated `<= MAX_HYGIENE_COUNT` (100,000; if any exceeds the bound, Desktop
    /// records `"hygiene.count_out_of_range"` locally only and sends the status-only failure
    /// receipt `status: Failed, hygiene: None, notes: None` — never clamped), validated by
    /// `check_nested_hygiene` and projected through `DesktopNewProjectPolicy.ReceiptJsonFor` →
    /// `RepoGitPolicy.ProjectHygieneReceipt` (§5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hygiene: Option<HygieneReceipt>,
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
    /// Current user autonomy dial setting (strictly `0..=100`), reported as fact when changed
    /// mid-run so Brain updates its ask-or-run decisions (no local dial check in Full mode).
    /// Desktop, Gateway (`tamma-brain-protocol` / `tamma-brain-server`), and Elsa MUST
    /// explicitly validate `<= 100` and reject `101..=255` (validation error / HTTP 400)
    /// before Brain reads it; NEVER silently clamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy_dial: Option<u8>,
}

// Additions to RunSummary:
pub struct RunSummary {
    // ... existing fields ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumption_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<NarrationCue>,
}

// Additions to event_kind:
pub mod event_kind {
    // ... existing constants ...
    pub const NARRATION: &str = "narration";
    pub const INTERVENTION_APPLIED: &str = "intervention.applied";
    pub const INSIST_ACKNOWLEDGED: &str = "insist.acknowledged";
    pub const RUN_INTERRUPTED: &str = "run.interrupted";
    pub const STEP_SKIPPED: &str = "step.skipped";
}
```

### 2.9 Separating Test-Command Selection from `test.run` (Level 30) Authorization & Confinement

Today two separate checks in Desktop block an unconfirmed test command even when the user's dial is 75:
1. `brain_exec.rs:813` rejects any argv not in `confirmed` (`!confirmed.contains(&argv)` → `governance.denied`).
2. `shell_gate` (`crates/tammad/src/brain_exec.rs:2421`, invoked with `authorize_cloud_action_at_level` in `engine.rs:7299`) performs local dial checks and classifies only confirmed pinned checks as `test.run` (level 30) while classifying unconfirmed commands as `shell.run.local` (level 40 inside a verified sandbox, level 85 unsandboxed—which also auto-runs at dial ≥ 90 per `tamma-decide/src/matrix/env_facts.rs:389`).

Under Full mode v3 (with Choice #1 decided: **Brain decides ask-or-run per step**, zero local dial check in Desktop), **command selection**, **Brain authorization**, and **Desktop execution safety** are cleanly separated:

1. **Command Selection (Brain):**
   - Desktop reads tracked manifests at the pinned base commit (`check_pin::at_commit` at `resolved_base_oid`—never from agent-edited working-tree files, symlinks, submodules, or repo overrides) and reports `ProjectCheckFacts`.
   - Brain selects the command: if `has_confirmed_test && pin_intact` OR (`test_candidate_count == 1 && test_unambiguous && test_pin_eligible && pin_intact`), Brain selects it automatically with no confirmation card (`CheckSpec { source: ManifestDiscovered, ... }`). Only if missing (`0`), ambiguous (`>= 2`), ineligible, or `!pin_intact` does Brain emit `AwaitHuman`.
2. **Action Authorization (Brain — `test.run` Level 30 vs. Reported Dial):**
   - Remove `always_escalate: true` from `test_command.rs:551`.
   - Desktop reports `autonomy_dial` (default 75) in `ClientStartFacts` (and on `StepReceipt` if changed mid-run) and performs **no local dial check** in Full mode.
   - **Brain** compares `test.run` (level 30) against the user's reported `autonomy_dial`:
     - At dial ≥ 30 (including default 75), Brain emits `StepApprovalMode::Auto` and narrates execution directly.
     - At dial < 30 (e.g., dial 25), Brain emits `AwaitHuman(ActionApproval)` before dispatching `VerifyGate`.
3. **Desktop Execution Safety — Eligible Pinned Check & Confinement Enforcement (`brain_exec.rs:813, 2421`):**
   - A command enters the run's `eligible_pinned_checks` set if and only if **either** (a) the user confirmed it and its pin matches `resolved_base_oid`, **or** (b) Brain selected `CheckSource::ManifestDiscovered`, the command was discovered strictly from `ProjectChecks::tracks` at `resolved_base_oid` (unmodified since base commit, no symlinks), and the command matches the Action Catalog's known test-runner map.
   - `brain_exec.rs:813` checks `eligible_pinned_checks.contains(&argv)` and verifies confinement (`CheckConfinement::Sandboxed` with verified sandbox + scratch dir, OR on a host without a sandbox only while the worktree matches the base commit with zero gitignored entries per `brain_exec.rs:2452-2465` / TAM-110).
   - **Explicit failed-pin / failed-confinement refusal (independent of dial):** Because Desktop performs no local dial check in Full mode—and normal `shell.run.local` scoring would auto-run at 40 sandboxed or 85 at dial ≥ 90 (`env_facts.rs:389`)—when `!pin_intact` (`pin.verify(...) != Some(Verdict::Unchanged)`) or confinement fails (`CheckConfinement::SandboxFailed`, or dirty/ignored unsandboxed worktree), `DaemonExecutor::verify_gate` MUST **refuse execution immediately** with `CallOutcome::blocked("verify_gate.pin_broken")` or `CallOutcome::blocked("verify_gate.confinement_failed")` (allowlisted in `protocol.rs`) plus `check_facts.pin_intact = false`. Brain receives the structured refusal fact and emits `AwaitHuman` asking the user to inspect/re-authorize or halt. Pin integrity and confinement are never bypassed at any dial (75, 90, or 100).

---

## 3. Audit Disposition by Group (All 49 Rows Accounted For)

Every row from `.claude/scratch/full-mode/hardcoded-audit-2026-12-17.md` (rows **1–49**) is classified as:
- **`moved`** — Decision moves to Brain (Elsa workflow/policy/trigger/router); Desktop executes directives, enforces execution-safety limits, and reports facts/refusals.
- **`kept-as-fact`** — Remains in Desktop as local fact reporting, user control propagation, or unreachable-Brain HTTP transport retry.
- **`needs-owner-decision`** — Requires explicit owner choice in Lawh (§7; 0 remaining — both choices decided 2026-12-17).

**Totals:** **46 `moved` · 3 `kept-as-fact` · 0 `needs-owner-decision` = 49 / 49 rows.** (Both Owner Choice #1 and Owner Choice #2 were decided on Lawh on 2026-12-17; see §7.)

---

### Group 1: Which Flow Runs & Workflow Chaining (Rows 1, 2, 3, 4, 18, 20, 48)

- **Protocol changes:** `StartRunRequest.workflow_id` accepts `"auto"` (or any registered Elsa ID); `StartRunResponse.workflow_id` returns the resolved concrete ID (sealed into `RunClaims` and persisted by `driver.rs`); `ClientStartFacts` carries `chat_settled_count`, `project_facts`, `caller_kind`, and closed labels.
- **Moves to Brain (Elsa):**
  - `BrainCellWorkflowRouter` in `BrainCellBridgeService.StartAsync` resolves `"auto"` to registered Elsa roots (`desktop-work`, `desktop-debug`, `desktop-issue-cycle`, `desktop-triage`, `new-project`). Lite-only IDs `bugfix-fast` and `parallel-feature` are dropped in Full mode.
  - Unified `DesktopWorkWorkflow` (`desktop-work`) runs requirements as its opening phase (skipping when clear or settled) and transitions directly into `desktop-issue-cycle` / `desktop-debug` / `desktop-coding` inside one root run.
  - Issue-intake routing (`origin: issue`) and debug-vs-coding selection live exclusively in Elsa.
- **Desktop keeps as fact-reporting:** Capturing scrubbed request/issue context, counting settled chat Q&As, passing closed `tamma:*` labels, and keeping full local text on-device when `request_held_locally: true`.

| Row | Sev | Current Desktop Decision | Status | Target Design |
|---|---|---|---|---|
| 1 | High | `cloud_playbook` keyword routing (`orc.rs:1096-1112`) | **moved** | Delete `cloud_playbook` in Full mode; send `workflow_id: "auto"` and persist resolved `StartRunResponse.workflow_id`. |
| 2 | High | 3-name `tamma-ai.*` allowlist (`engine.rs:692-703`) | **moved** | Remove 3-name gate; Desktop accepts any resolved `workflow_id` Brain returns. |
| 3 | High | Local `requirements.gate_work` holding work runs (`orc.rs:2550`) | **moved** | Brain's unified `desktop-work` workflow decides whether requirements runs first. |
| 4 | High | Two-run wrapper chaining requirements → issue-cycle (`engine.rs:7105`) | **moved** | Single Brain root run chains requirements into work via Elsa stages/sub-workflows. |
| 18 | High | "Work on issue N" always starts local `adl.issue-to-pr` (`intake.rs:51`) | **moved** | In Full mode, issue intake starts a Brain run (`origin: issue`, `workflow_id: "auto"`). |
| 20 | High | Local label + `cause_unknown` fallback picking debug/coding (`devruns/driver.rs:80`) | **moved** | Desktop sends closed labels + `cause_unknown` fact; Elsa routes 100% of dev runs. |
| 48 | Low | Orc prompt hardcoding `adl.issue-to-pr` (`orc/intent.rs:14`) | **moved** | Full-mode Orc prompt calls Brain start (`workflow_id: "auto"`), naming no local flow. |

---

### Group 2: Triggers & Pull-Driven Hygiene (Rows 21, 22, 43)

- **Protocol changes:** `POST /v1/triggers/fire` (`TriggerKind::{ProjectAdded, ProjectOpened, ProjectRemoved, RepoPulled, IssueQueued, ManualProjectCheck, QueuedWorkReady}`, required-iff-`RepoPulled` `PullFacts`, required non-empty `client_request_id`, `trigger_fire_id`, `queue_id`, `TriggerDecision::{StartRun, AttachExisting, Queued, Deferred, NoOp}`) and `POST /v1/triggers/pending` (`DueTrigger` with `PendingTriggerKind::{QueuedWork, PullHygieneFollowUp}`, `next_poll_ms`).
- **Moves to Brain (Elsa Desktop Cell):**
  - `BrainCellTriggerService` in `Tamma.ElsaServer` handles `project_added`, `project_opened`, `project_removed`, `repo_pulled`, `issue_queued`, `manual_project_check`, and `queued_work_ready`.
  - **Atomic check-and-start & required idempotency across all triggers:**
    - Every trigger check-and-start across `repo_pulled`, `project_added` (`new-project`), `manual_project_check`, and follow-up claims acquires a **per-`(tenant_id, seat_id, project_id)` Postgres transaction-scoped advisory lock** (`pg_advisory_xact_lock`) before inspecting active runs, updating pending pull markers, or starting a workflow—guaranteeing concurrent requests can never start overlapping hygiene or onboarding checks.
    - `FireTriggerRequest.client_request_id` is **required** (non-empty; HTTP 400 if missing/empty). `desktop_trigger_idempotency (tenant_id, seat_id, project_id, client_request_id, payload_hash, response_json, expires_at_utc, PRIMARY KEY (tenant_id, seat_id, project_id, client_request_id))` is checked inside the same advisory-locked transaction:
      - **Transport replay (same `client_request_id` + identical payload hash):** returns the exact cached `TriggerDecision` without mutating state or double-starting a run. Conflicting payload hash for the same `client_request_id` returns HTTP 409 `Conflict`. Before resending any outstanding `repo_pulled` request on transport retry, Desktop **re-checks the stopped-check guard** (`effective_base..target_head_oid`) and **drops** the queued retry if the guard now applies. As server-side defense in depth (e.g., an in-flight retry), when cancelling a `repo-hygiene`/`new-project` run, Desktop sends its captured `stopped_hygiene_seq` on `POST /v1/workflows/cancel` (persisted per `(tenant_id, seat_id, device_id, project_id)`), and Brain refuses any `repo_pulled` for that checkout whose `pull_facts.hygiene_seq <= stopped_hygiene_seq` with `TriggerDecision::NoOp { reason_code: "stopped_interruption_open" }`.
      - **Fresh evaluation after `Deferred.retry_after_ms` (new `client_request_id`):** Desktop generates a **new** `client_request_id` and recomputes fresh `PullFacts` over `effective_base..HEAD` after `retry_after_ms`, so Brain runs a fresh evaluation rather than replaying the cached `Deferred`.
  - **No weekly hygiene cron schedule (Choice #2 decided 2026-12-17, Lawh: "smarter than weekly, on pull"):** Neither Desktop nor Brain creates a weekly cron schedule for `repo-hygiene`. Instead, ongoing hygiene is driven by **`TriggerKind::RepoPulled`** (requires `pull_facts: Some(...)`; missing `pull_facts` on `RepoPulled` or present `pull_facts` on any other trigger is rejected with HTTP 400):
    - **Relevance filter:** Brain skips silently (`TriggerDecision::NoOp { reason_code: "no_hygiene_relevant_changes" }`) when `commits_received == 0` or none of `ignore_files_changed`, `hygiene_relevant_files_changed`, or `tracked_files_added` is true.
    - **Coalescing rapid pulls without dropping changes:** If a relevant `repo_pulled` arrives inside Brain's rapid-pull debounce window with no active run yet, Brain returns `TriggerDecision::Deferred { retry_after_ms, reason_code: "pull_coalescing" }` (never a terminal `NoOp`). Because Desktop leaves `last_hygiene_head_oid` unchanged on `Deferred` and sends a fresh evaluation with a **new** `client_request_id` after `retry_after_ms`, no extra server-side coalescing state is needed.
    - **Never overlap AND never drop a relevant pull during an active scan (`desktop_pending_pulls`, bound to originating checkout):** Add minimal cell-local marker table `desktop_pending_pulls (tenant_id, seat_id, device_id, project_id, updated_at_utc, PRIMARY KEY (tenant_id, seat_id, device_id, project_id))`:
      - When a **relevant** `repo_pulled` arrives from authenticated `device_id` while a `repo-hygiene` or `new-project` run is already active for `(tenant_id, seat_id, project_id)`, Brain atomically upserts `(tenant_id, seat_id, device_id, project_id, now)` into `desktop_pending_pulls` under the advisory lock and returns `TriggerDecision::AttachExisting` (zero overlapping runs, zero dropped pulls).
      - When the active `repo-hygiene` or `new-project` run finishes for **any** reason (`Complete` / `Halt` / `Escalate` / `Cancel`), `BrainCellBridgeService` calls `BrainCellTriggerService.PromoteAfterRunFinishAsync(tenant_id, seat_id, project_id, finished_by_device_id, was_cancelled)` under the advisory lock: on non-`Cancel` finish, Brain promotes every `desktop_pending_pulls` row for `(tenant_id, seat_id, project_id)` into a checkout-bound `pending` row in `desktop_pending_triggers` (`kind = 'pull_hygiene_follow_up'`, `target_device_id = pending_pull.device_id`, `queue_id = NULL`, `workflow_id = 'repo-hygiene'`); on `Cancel`, Brain still promotes every **other** device's marker (`device_id != finished_by_device_id`) and skips only the cancelling device's own marker (only the stopping device's own work is held by its interruption).
      - **Checkout binding prevents cross-device loss:** `POST /v1/triggers/pending` returns a `PullHygieneFollowUp` **only** to `target_device_id == authenticated device_id` (with `project_id` in `request.project_ids`). On claim (`POST /v1/triggers/fire { trigger: RepoPulled, trigger_fire_id, pull_facts, client_request_id }`), any request from a different `device_id` is rejected (HTTP 403) without consuming the trigger, so another device lacking the pulled commits can never consume it.
    - **Run & narrate when needed:** When Brain decides a hygiene run is warranted, it clears any matching `desktop_pending_pulls` marker (and marks any claimed `trigger_fire_id` as `claimed`) under the lock and returns `TriggerDecision::StartRun` for `repo-hygiene` with a plain-English `NarrationCue`.
  - **Desktop-cell work queue (`BrainCellTriggerService` + Desktop-cell Postgres, Row 38):** Because `TenantScheduledTriggerService` and `ControlPlaneDbContext` are not registered in Desktop cells (`Program.cs:406-450`), concurrency-queued work (`TriggerDecision::Queued`) and pending pull follow-ups use cell-local Postgres tables:
    - `desktop_queued_work`: `(queue_id PRIMARY KEY, tenant_id, seat_id, project_id, workflow_id, priority, enqueued_at_utc, status [queued|promoted|claimed|cancelled])`.
    - `desktop_pending_triggers`: `(trigger_fire_id PRIMARY KEY, kind [queued_work|pull_hygiene_follow_up], queue_id NULLABLE, target_device_id NULLABLE, tenant_id, seat_id, project_id, workflow_id, status [pending|claimed|expired|cancelled], claimed_by_device_id, run_id, expires_at_utc)` with `UNIQUE (queue_id)` (non-null) and partial `UNIQUE (tenant_id, seat_id, target_device_id, project_id) WHERE kind = 'pull_hygiene_follow_up' AND status = 'pending'`.
    - **Promotion when runs finish:** Whenever an active run finishes (`Complete`/`Halt`/`Escalate`/`Cancel`), `BrainCellBridgeService` invokes `BrainCellTriggerService.PromoteAfterRunFinishAsync(tenant_id, seat_id, project_id, finished_by_device_id, was_cancelled)` under the per-project advisory lock to promote (a) `desktop_pending_pulls` markers into device-bound `pull_hygiene_follow_up` rows (all devices on non-`Cancel` finish; every **other** device `device_id != finished_by_device_id` on `Cancel`) and (b) the highest-priority `desktop_queued_work` item into `queued_work` (`target_device_id = NULL`) when concurrency slots free.
    - **Ownership & idempotent delivery:** `POST /v1/triggers/pending` returns only `pending` items owned by the authenticated `(tenant_id, seat_id)` whose `project_id` is in `request.project_ids` AND (`target_device_id IS NULL OR target_device_id == authenticated device_id`). Claiming via `POST /v1/triggers/fire` (`QueuedWorkReady` with `trigger_fire_id` + `queue_id`, or `RepoPulled` with `trigger_fire_id` + `pull_facts` from `target_device_id`) atomically transitions `pending` → `claimed` under the advisory lock: for `QueuedWorkReady`, concurrent devices get `AttachExisting` / `NoOp("already_claimed")`; for `PullHygieneFollowUp`, wrong devices get HTTP 403; retries by the claiming device with the same `client_request_id` replay the same `StartRunResponse`.
    - `project_removed` cancels unclaimed `pending` triggers, `desktop_pending_pulls`, and `desktop_queued_work` items for `(tenant_id, seat_id, project_id)`.
- **Desktop keeps as fact-reporting & local `last_hygiene_head_oid` lifecycle:**
  - Emitting `project_added`, `project_opened`, and `project_removed` from `ipc/threads.rs` to the Orchestrator.
  - Detecting incoming commits on a project's local branch from pulls (`git pull` or `git fetch` + merge/rebase, by the user, an IDE, or Tamma) via local git ref watching and computing closed `PullFacts` (zero paths/diffs) → `POST /v1/triggers/fire(repo_pulled)`.
  - **`last_hygiene_head_oid` lifecycle (persisted locally per project in SQLite, never sent to Brain):**
    - **Pinned `target_head_oid` & `hygiene_seq` capture:** Whenever Desktop starts a hygiene evaluation or onboarding check (`new-project`, standalone `repo-hygiene`, or any `repo_pulled` fire), it captures **`target_head_oid = HEAD` at start/probe time** together with the checkout's monotonic **`hygiene_seq`** (incremented on each observed pull/HEAD advance) and associates both with that `run_id` (or trigger call). Every completion advance and stop record uses this pinned `target_head_oid` (and `stopped_hygiene_seq = run.hygiene_seq` on `POST /v1/workflows/cancel`)—never a newer `HEAD` that arrived mid-scan.
    - **Initialization:** Set to the run's pinned **`target_head_oid`** when `new-project` completes its `repo-hygiene` step (remains `NULL` for empty/unborn repos with no `HEAD`; for pre-existing projects upgraded to Full mode v3 with no stored OID, seeded to the first completed onboarding/hygiene run's pinned `target_head_oid`).
    - **Unified stopped-check baseline (`effective_base`) for ALL pull sources & transport retries (`LivePull`, `OnProjectOpen`, `PullHygieneFollowUp`, and queued retries):** When the user stops/cancels a `repo-hygiene` or `new-project` run, Desktop stores `stopped_head_oid = target_head_oid` (the stopped run's pinned OID) on the local `flow_interruptions` row (`status = 'open'`), sends `stopped_hygiene_seq` on `/v1/workflows/cancel`, and leaves `last_hygiene_head_oid` unadvanced. Before computing `PullFacts` for **any** pull source—and **before resending any outstanding `repo_pulled` request on transport retry**:
      - If an open interruption exists for `repo-hygiene`/`new-project` with a `stopped_head_oid` that is **not** already an ancestor of `last_hygiene_head_oid`, set **`effective_base = stopped_head_oid`** (otherwise `effective_base = last_hygiene_head_oid`, falling back to `old_head` on non-ancestor rebase/force-pull).
      - If `effective_base..target_head_oid` is empty (including `HEAD == stopped_head_oid`), do **NOT** fire (and **drop** any queued transport retry for) `repo_pulled`—stopped commits are followed up **only** through the Orchestrator's interruption prompt (§4 / Spec §3.3).
      - If `effective_base..target_head_oid` is non-empty, compute `PullFacts` strictly over `effective_base..target_head_oid` (so neither a reopen, an unrelated live pull, nor a stale transport retry can ever re-trigger the stopped check).
    - **When `last_hygiene_head_oid` advances (ONLY monotonically forward, ONLY to a pinned OID):**
      1. When a `repo-hygiene` run (or `new-project`'s hygiene step) **completes** (`Decision::Complete` — clean, fixed, or confirmed skip on `AwaitHuman`) → advance to that run's pinned `target_head_oid`.
      2. When Brain explicitly decides a pull is **not relevant** (`TriggerDecision::NoOp { reason_code: "no_hygiene_relevant_changes" }`) → advance to that trigger call's pinned `target_head_oid`.
      3. When the user resolves an open stopped-hygiene interruption as **Leave it** (`FLOW.INTERRUPTION.RESOLVED { resolution: "left_undone" }`) → advance to `stopped_head_oid` **only if** `last_hygiene_head_oid` is unset or an ancestor of `stopped_head_oid` (never moving an already-advanced checkpoint backwards).
    - **When it NEVER advances:** Never advance on step/run **failure** (`Failed`, `Halt`, `Escalate`, transport error), **`Deferred`**, **`AttachExisting`**, or **user stop/cancel**.
  - Polling `/v1/triggers/pending` at Brain's `next_poll_ms` to claim promoted `QueuedWork` and device-bound `PullHygieneFollowUp` items idempotently.

| Row | Sev | Current Desktop Decision | Status | Target Design |
|---|---|---|---|---|
| 21 | High | `project.add` directly starts local `repo-hygiene` (`ipc/threads.rs:386`) | **moved** | `project.add` notifies Orchestrator → `POST /v1/triggers/fire(project_added)` → Brain `new-project`. |
| 22 | High | `project.add` creates local weekly Monday 09:00 UTC schedule (`repo_hygiene.rs:809`) | **moved** | Decided (2026-12-17, Lawh): Remove weekly cron completely (no Desktop or Brain cron); ongoing hygiene is Brain-decided on `TriggerKind::RepoPulled` (live pulls + offline pulls detected on project open). |
| 43 | Medium | Local hygiene dedup & 10-min `project-opened` cooldown (`repo_hygiene.rs:858`) | **moved** | Brain deduplicates active runs (`AttachExisting`), collapses rapid pulls, and skips irrelevant pulls (`NoOp`). |

---

### Group 3: Gates, Asks & Autonomy (Rows 5–17, 19, 23, 37, 39–41)

- **Protocol changes:** `ClientStartFacts`, `StartRunResponse.decision` (enabling preflight `AwaitHuman` at start), `StepDirective.approval_policy`, `AwaitHumanDirective.insistence` + `allow_auto_answer` + `answer_stays_local`, `ExactCall::DoneFacts` + `TrackerAction`, and `StepReceipt` fields (`check_facts`, `check_results`, `done_checks`, `premerge_facts`, `review_verdict`, `hygiene`).
- **Moves to Brain (Elsa):**
  - **Test-command selection & preflight gates (Rows 5–9, 17, 19, 37, 40, 41):** Brain decides command selection (ask only when missing, ambiguous, or pin broken), unattended/agent policy (`caller_kind`), onboarding/tutorial gating (`tutorial_completed`), intake readiness, provider readiness per required role (`provider_offers`), wait auto-answer (`allow_auto_answer`), and request handling without a local 4,256-char block.
  - **Completion, review, verification & delivery verdicts (Rows 10–14, 39 — settled by Rule 1):**
    - Row 10: Before `Complete`, Brain runs `ExactCall::DoneFacts`; Desktop measures all local `DoneGate` checks and returns `DoneCheckFact[]`; Brain decides `Complete` vs repair vs `AwaitHuman(not_done)`. Desktop never overrules `Decision::Complete`.
    - Rows 11–12: Desktop reports `PreMergeFacts` (`checked_tree_matches`, `secret_scan_clean`, `base_current`, `remote_exists`, `head_detached`) and enforces execution-safety limits (hard refusal to push a staged secret per `REPO-HYGIENE-CONTRACT.md`, reported as `blocked-secret`). Brain owns pre-merge and delivery verdicts and emits `AwaitHuman(ActionApproval)` when confirmation is needed.
    - Row 13: Desktop parses the reviewer reply (`brain_exec.rs:1757`) into the closed factual `ReviewVerdict` enum (`approved | changes_requested | needs_discussion | rejected | unclear`) + `review_issues`; Brain (`DesktopCyclePolicy` + `DesktopFindingRisk`) decides approval or human escalation.
    - Row 14: Brain sends `CheckSpec.required`; Desktop reports per-check `CheckResultFact[]`; Brain evaluates pass/fail.
    - Row 39: Brain emits `ExactCall::TrackerAction { action: "close_issue" }` after deciding completion.
  - **Repo-hygiene approval (Row 23):** Driven by Brain's `new-project` / `repo-hygiene` `propose` → `approve` → `apply` flow, with local proposal fingerprinting (§5).
  - **Local autonomy dial (Rows 15–16 — `moved`, Owner decision 2026-12-17, Lawh):** Desktop reports `autonomy_dial` as a fact (`ClientStartFacts` and `StepReceipt` if changed mid-run) with **zero local dial check and no local floor** in Full mode. Brain decides ask-or-run for every step (and Orchestrator tool calls in Full mode), emitting `AwaitHuman` whenever confirmation is needed.
- **Desktop keeps as fact-reporting & execution safety:** Base-commit check pinning (`check_pin::at_commit`), sandbox confinement enforcement (`CheckConfinement`), secret-push refusal (`blocked-secret`), proposal fingerprint verification (`repo_hygiene.rs:446`), measuring `DoneCheckFact[]`/`PreMergeFacts`/`CheckResultFact[]`/`ReviewVerdict`, inventorying `provider_offers`, and wire scrubbing.

| Row | Sev | Current Desktop Decision | Status | Target Design |
|---|---|---|---|---|
| 5 | High | Pre-start test-command gate before Full run (`engine.rs:7113`) | **moved** | Desktop sends `ProjectCheckFacts`; Brain selects or emits preflight `AwaitHuman`. |
| 6 | High | Standalone `brain.run.start` held/stopped on test-command card (`ipc/brain.rs:164`) | **moved** | Desktop sends `caller_kind` + `ProjectCheckFacts`; Brain owns unattended/agent handling. |
| 7 | High | Test-command card hardcodes `always_escalate: true` (`test_command.rs:551`) | **moved** | Remove `always_escalate: true`; separate selection from `test.run` (level 30) authorization (§2.9). |
| 8 | High | Desktop drops unconfirmed test/lint commands locally (`test_command.rs:1272`) | **moved** | Base-pinned discovered checks enter `eligible_pinned_checks` inside confinement (§2.9); Brain decides run/ask/skip. |
| 9 | High | Hard block on Brain runs until local tutorial finishes (`ipc/brain.rs:143`) | **moved** | Desktop reports `tutorial_completed` fact; Brain decides onboarding gating. |
| 10 | High | Desktop's 18 done-checks overrule `Decision::Complete` (`completion.rs:2456`) | **moved** | Desktop runs `ExactCall::DoneFacts` and returns `DoneCheckFact[]`; Brain owns `Complete` vs repair/ask verdict. |
| 11 | High | Local pre-merge checks & ask before push/PR/merge (`engine.rs:7824`) | **moved** | Desktop reports `PreMergeFacts` (enforcing only local execution safety: secret-push refusal → `blocked-secret`); Brain decides delivery. |
| 12 | High | Private `delivery.verified && approved` flags + local ask (`brain_exec.rs:1091`) | **moved** | Brain tracks verify/review state and emits `AwaitHuman(ActionApproval)`; Desktop reports `checked_tree_matches`. |
| 13 | High | Desktop computes `review_approved` from reviewer text (`brain_exec.rs:619`) | **moved** | Desktop reports closed factual `ReviewVerdict` (`approved`/`changes_requested`/`needs_discussion`/`rejected`/`unclear`) + `review_issues`; Brain decides approval/routing. |
| 14 | High | Desktop rule: tests+lint required, build optional (`brain_exec.rs:924`) | **moved** | Brain sends `CheckSpec.required`; Desktop reports per-check `CheckResultFact[]`; Brain evaluates gate. |
| 15 | High | Local autonomy dial checked before every Brain step (`brain_exec.rs:176`) | **moved** | Decided (2026-12-17, Lawh): Desktop reports `autonomy_dial` as fact with zero local dial check/floor in Full mode; Brain decides ask-or-run per step. |
| 16 | High | Local Orchestrator tool calls checked against local dial (`orc.rs:2387`) | **moved** | Decided (2026-12-17, Lawh): Paired with Row 15—Desktop reports `autonomy_dial`; Brain governs ask-or-run in Full mode. |
| 17 | High | Unconfirmed checks turn start into proposal card (`orc.rs:2453`) | **moved** | Removed in Full mode; start goes to Brain with `ProjectCheckFacts`. |
| 19 | High | Local up-front readiness verdict blocking issue start (`intake.rs:983`) | **moved** | Brain computes readiness from issue + client facts. |
| 23 | High | Local hygiene "suggested fixes" approval (`repo_hygiene.rs:386`) | **moved** | Brain drives `propose` → `approve` (with Brain insistence for secrets) → `apply` (Desktop checks proposal fingerprint). |
| 37 | Medium | Hardcoded "never auto-approve" on Brain requirements waits (`requirements/driver.rs:1456`) | **moved** | Brain sets `AwaitHumanDirective.allow_auto_answer` explicitly. |
| 39 | Medium | Issue closed only when Desktop completion check passes (`intake.rs:1363`) | **moved** | Brain emits `ExactCall::TrackerAction { action: "close_issue" }` after completion decision. |
| 40 | Medium | Refusing start unless every role has a ranked AI account (`engine.rs:2472`) | **moved** | Desktop reports `provider_offers` facts; Brain checks only roles the chosen flow needs. |
| 41 | Medium | Desktop refuses requests outside 1..4,256 chars (`brain_exec.rs:2066`) | **moved** | Keep full request on device (`request_held_locally: true`), send scrubbed/clipped preview + `request_char_len`. |

---

### Group 4: Step Content & Step Ordering (Rows 32, 33, 34, 35, 36, 42, 44, 46, 47, 49)

- **Protocol changes:** `StepDirective.step_kind`, `StepDirective.narration`, `StepDirective.output_schema`, `ExactCall::VerifyGate.checks` (`CheckSpec[]`), atomic `ExactCall::GitAction` (`base_ref`, `allow_detached`), `StepReceipt.unsupported_tools`, `RunSummary.assumption_reason`.
- **Moves to Brain (Elsa):** Check specifications, atomic delivery sequencing, review invalidation after repair, base branch selection, detached-HEAD handling, reviewer output format inside `compiled_brief`, narration text, generic child workflow dispatch, and assumption-reason labeling.
- **Desktop keeps as fact-reporting:** Advertising `supported_tools` and reporting `unsupported_tools` if requested (Row 35); reporting git ref facts; passing `compiled_brief` verbatim.

| Row | Sev | Current Desktop Decision | Status | Target Design |
|---|---|---|---|---|
| 32 | Medium | Fixed check-name → command table (`brain_exec.rs:784`) | **moved** | Desktop resolves confirmed/base-pinned checks by `CheckSpec` from Brain; no hardcoded fallback table. |
| 33 | Medium | Expanding `open_pull_request` into push + PR + local merge (`brain_exec.rs:1178`) | **moved** | Brain emits one atomic `GitAction` per step (`push`, `open_pull_request`, `merge`). |
| 34 | Medium | Clearing local `delivery.approved` on any failed step (`brain_exec.rs:1457`) | **moved** | Brain's Elsa state machine routes failed/revised work back through `review`. |
| 35 | Medium | Fixed role→tool table blocking unknown tools (`brain_exec.rs:1517`) | **kept-as-fact** | Desktop advertises `supported_tools` in `ClientStartFacts` and reports `unsupported_tools` if requested; Brain owns role→tool policy. |
| 36 | Medium | Branching behavior on `stage_id` strings `sync`, `clarify`, triage (`brain_exec.rs:1417`) | **moved** | Desktop dispatches strictly on `StepDirective.step_kind` and `ExactCall` variants, never `stage_id` string matching. |
| 42 | Medium | Desktop picks checkout base ref & refuses detached HEAD (`engine.rs:7425`) | **moved** | Desktop reports git facts; Brain sends `GitAction.base_ref` and `allow_detached` (or asks user). |
| 44 | Medium | Accepting only `desktop-coding` children & local depth cap (`brain_exec.rs:1390`) | **moved** | `RemoteRunDriver` executes any child `workflow_id` generically (preserving v3 claims); depth enforced by Brain. |
| 46 | Low | Appending JSON output instructions to reviewer brief (`brain_exec.rs:388`) | **moved** | Brain includes full format instructions in `compiled_brief` + `output_schema`; Desktop passes verbatim. |
| 47 | Low | Hardcoded chat note when `awaiting_human` (`engine.rs:7190`) | **moved** | Orchestrator renders `NarrationCue` from Brain using the canonical chat envelope (§4.1). |
| 49 | Low | Local round count labeling requirements doc "on assumptions" (`requirements/driver.rs:1382`) | **moved** | Desktop renders `RunSummary.assumed` and `RunSummary.assumption_reason` from Brain. |

---

### Group 5: Retries, Timeouts, Polling & Concurrency (Rows 24–31, 38, 45)

- **Protocol changes:** `StepDirective.timeout_ms`, `StepDirective.poll_interval_ms`, `StepDirective.retry_policy` (`max_retries`, `backoff_base_ms`, `backoff_max_ms`, `max_turn_resumes`), `AwaitHumanDirective.expires_at_ms` + `poll_interval_ms`, `StepReceipt.timed_out` / `interrupted` / `attempts_used`, `TriggerDecision::{Queued, Deferred}`.
- **Clear separation of transport retry vs. workflow retry & recovery:**
  - **Transport retries (Desktop, Row 29 — `kept-as-fact`):** Bounded HTTP retry ONLY when Brain itself is unreachable (`503`, `429`, socket/TLS timeout), honouring `ApiErrorBody.retry_after_ms` and reusing `client_request_id` for idempotency. Never starts a new run.
  - **Workflow retries & recovery (Brain, Rows 24, 26, 28, 30, 31 — `moved`):** Brain sets per-step `retry_policy`, `timeout_ms`, and `poll_interval_ms` and decides all step retries, repair loops, and run-level continuations. Desktop **removes** the auto-restart loop (`engine.rs:7206-7253`) completely: on `BRAIN.UNKNOWN_INSTANCE`, `Halt`, or `Failed`, Desktop never creates a new Brain run on its own—it surfaces the verbatim error/status to the Orchestrator so the user sees what happened and may explicitly start a new run.
- **Moves to Brain (Elsa):** Concurrency limits & issue queue ordering (Row 38 via `TriggerDecision::Queued`), wait deadlines (Row 27), per-step retries/resumes/timeouts (Rows 28, 30, 31), and polling cadence (Row 45).
- **Desktop keeps as fact-reporting:** Propagating user Stop/teardown to `POST /v1/workflows/cancel` (Row 25); unreachable-Brain HTTP transport retry (Row 29).

| Row | Sev | Current Desktop Decision | Status | Target Design |
|---|---|---|---|---|
| 24 | Medium | Infinite auto-restart of unfinished/expired runs (`engine.rs:7206`) | **moved** | Delete Desktop auto-restart completely. Recovery/workflow retries belong to Brain; Desktop surfaces failure/loss to user and never starts a new run on its own. |
| 25 | Medium | Cancelling Brain run when local workflow row inactive (`engine.rs:7163`) | **kept-as-fact** | Local wrapper row removed; user Stop/teardown directly calls `POST /v1/workflows/cancel`. |
| 26 | Medium | Mapping unknown status / `UNKNOWN_INSTANCE` to `"expired"` (`brain_exec.rs:2164`) | **moved** | Surface Brain's `ErrorCode` / `HaltCode` verbatim; never remap into an automatic restart. |
| 27 | Medium | Ignoring `AwaitHumanDirective.expires_at_ms` (`driver.rs:1108`) | **moved** | Honour `expires_at_ms` (`0` = explicit no deadline; non-zero = countdown + expiry poll). |
| 28 | Medium | Ignoring `StepDirective.max_retries` (`protocol.rs:321`) | **moved** | Driver honours Brain's `retry_policy.max_retries` (falling back to `max_retries`) and reports `attempts_used`. |
| 29 | Medium | Transient Brain HTTP retry (3 attempts, 250ms→5s) & 15s wait poll (`driver.rs:322`) | **kept-as-fact** | Keep bounded HTTP **transport** retry only when Brain is unreachable (honouring `retry_after_ms`); wait poll uses Brain's `poll_interval_ms`. |
| 30 | Medium | Hardcoded 15-min `CHECK_TIMEOUT` (`brain_exec.rs:95`) | **moved** | Enforce `StepDirective.timeout_ms` / `CheckSpec.timeout_ms`; report `timed_out: true`. |
| 31 | Medium | Hardcoded 10-min test timeout & max 2 turn resumes (`service.rs:86`, `devruns/driver.rs:499`) | **moved** | Enforce Brain's `timeout_ms` and `retry_policy.max_turn_resumes`; report `interrupted` / `timed_out`. |
| 38 | Medium | Max 2 issue runs/project, 4 total, oldest-first (`intake.rs:443`) | **moved** | Brain enforces concurrency limits & issue priority via `TriggerDecision::Queued`. |
| 45 | Low | 250 ms polling loop in `drive_cloud` (`engine.rs:7199`) | **moved** | Remove wrapper polling loop; `RemoteRunDriver` advances directly on `next-step` and Brain `poll_interval_ms`. |

---

## 4. Narration, Stop, Intervene, Insist-Never-Force, and Interruption Events

```mermaid
sequenceDiagram
    participant U as User (Chat / UI / CLI)
    participant O as Orchestrator (tammad)
    participant D as RemoteRunDriver
    participant B as Brain (Gateway + Elsa)

    U->>O: Add project / send request
    O->>B: POST /v1/triggers/fire (or /v1/workflows/start workflow_id="auto")
    B-->>O: StartRunResponse { workflow_id (resolved), decision, narration }
    O-->>U: Chat narration (ORC.MESSAGE.APPENDED with projectId, author, runId)

    loop Each StepDirective
        O-->>U: Chat narration: directive.narration.message
        D->>D: Execute ExactCall locally (respecting timeout_ms, CancellationToken)
        alt User clicks Stop or says "stop"
            U->>O: Stop
            O->>D: cancel_token.cancel() (clean local teardown)
            D->>B: POST /v1/workflows/cancel
            B-->>D: Decision::Halt(Cancelled { remaining_stages })
            O->>O: Record FLOW.INTERRUPTION.RECORDED (DCB + flow_interruptions)
            O-->>U: Chat narration: clean stop summary (work preserved)
        else User intervenes mid-run
            U->>O: "Skip AGENTS.md, only check secrets"
            O-->>U: "Passing your instruction to the active flow..."
            O->>D: signal_intervene(instruction)
            D->>B: POST /v1/workflows/intervene { run_token, kind, instruction }
            B-->>D: InterveneResponse { decision, narration, remaining_stages }
            opt kind == SkipStep
                O->>O: Record FLOW.INTERRUPTION.RECORDED (scope="step")
            end
            O-->>U: Chat narration: updated direction
        else Step completes normally
            D->>B: POST /v1/workflows/next-step { receipt (facts only) }
            B-->>D: NextStepResponse { decision }
        end
    end

    opt Brain returns AwaitHuman on an important step (e.g. tracked secret)
        B-->>D: Decision::AwaitHuman { question, options, insistence (is_follow_up=false) }
        O-->>U: Chat wait (kind="tamma_ai.waiting", runId, explanation + risk + Recommended)
        U->>O: Decline
        D->>B: POST /v1/workflows/respond { choice: "decline" }
        B-->>D: Decision::AwaitHuman { question: risk pushback, insistence (is_follow_up=true) }
        O-->>U: Brain's follow-up insistence prompt ("Fix now" vs "Yes, skip anyway")
        U->>O: Confirm skip
        D->>B: POST /v1/workflows/respond { choice: "decline" }
        B-->>D: Next directive (records insist.acknowledged, never forces)
        O->>O: Record FLOW.INTERRUPTION.RECORDED (action="skipped", scope="step")
    end
```

### 4.1 Narration Chat Envelope & Multi-Run Targeting (`projection.ts:1378-1413`)

`apps/desktop/src/lib/stores/projection.ts:1378-1413` drops any `ORC.MESSAGE.APPENDED` lacking `projectId` or `text`, and links inline replies to paused Brain runs via `kind === "tamma_ai.waiting"` + `runId` (`brainRunId`). Therefore:

- **Every narration event MUST carry the full chat envelope:**
  ```json
  {
    "projectId": "proj_acme_api",
    "text": "[New project check] Running repository hygiene scan...",
    "author": "orc",
    "messageId": "019b2c1a-...",
    "kind": "brain.narration",
    "runId": "run_019b2c1a...",
    "workflowId": "new-project",
    "stepSeq": 4,
    "stageLabel": "Repository hygiene",
    "importance": "normal"
  }
  ```
  DCB tags: `projectId`, `orcId`, `runId`, `workflowId`.
- **Wait prompts keep `kind: "tamma_ai.waiting"`** (plus `runId`, `waitId`, `projectId`, `author: "orc"`, `text`). Extend `apps/desktop/src/lib/stores/projection.ts:1399`—which currently extracts only `brainRunId = str(p, "runId")`—to also extract `brainWaitId = str(p, "waitId")` and attach both `brainRunId` and `brainWaitId` to the projected thread message row so inline chat replies bind directly to the exact `(runId, waitId)`.
- **Multi-run targeting:** When >1 Full-mode run is active in one project:
  - Narration prefixes `[<flowLabel>]` (or `[Issue #N]`) so the user can tell streams apart.
  - Inline replies under a `tamma_ai.waiting` message route directly to that `brainRunId` + `waitId`.
  - Free-form chat Stop / Intervene messages check for an explicit run match (e.g., *"stop the hygiene check"*) or active single run; if ambiguous across ≥ 2 active runs, the Orchestrator asks which run to target before calling `/v1/workflows/cancel` or `/v1/workflows/intervene`.

### 4.2 Stop & Intervene Runtime Wiring

- **`BrainRunRegistry` (in `tammad`):** Maps `project_id` → active Full-mode `run_id`s, each holding a `CancellationToken` (wired to `AgentPidRegistry` for clean local turn/process teardown), `workflow_id`, `flow_label`, and an intervention channel.
- **Stop:** Cancels `CancellationToken`, signals active local process/turn teardown (existing graceful-then-kill lifecycle, no hardcoded wall-clock SLA), calls `POST /v1/workflows/cancel`, records `FLOW.INTERRUPTION.RECORDED` (§4.4), and emits the closing stop narration.
- **Intervene:** Orchestrator classifies messages in a project with active Full runs into: Stop intent → cancel path; wait answer → `/v1/workflows/respond`; steering/skip/replan → `/v1/workflows/intervene`; unrelated read-only question → answer without disrupting the run.
- **Elsa-side intervention:** `BrainCellBridgeService.InterveneAsync` acquires `BrainCellInstanceLocks`, delivers an `InterventionSignal` to the suspended `WaitForDesktopStepActivity` or `WaitForHumanResponseActivity`, records `intervention.applied` (and `step.skipped` when `SkipStep`), and returns `InterveneResponse { decision, narration, remaining_stages }`.

### 4.3 Brain-Driven Insist-Never-Force

- **Zero pushback counter in Desktop.** Desktop never hardcodes "exactly 1 pushback" or intercepts declines locally.
- Every user answer—including a decline on an important wait—goes straight to `POST /v1/workflows/respond`.
- **Brain's Elsa policy** tracks whether it has already insisted on that wait: on the first decline of a high-risk wait (e.g., tracked secret), Brain may return a follow-up `Decision::AwaitHuman` with `insistence.is_follow_up = true` explaining the risk; on a subsequent decline (or explicit skip confirmation), Brain records `insist.acknowledged` and advances—never forcing or looping.

### 4.4 Interruption & Skip Event Recording and Orchestrator Follow-Up

Whenever the user **stops**, **cancels**, or **skips** a flow or a step (UI Stop, chat cancel, CLI cancel, `Intervene(SkipStep)`, or declining an optional / `insist` step), Desktop records a durable event so the Orchestrator can follow up later without ever auto-resuming.

#### Event Shape (Desktop DCB Event Store)

Follows `crates/tamma-workflows/src/events.rs` (`AGGREGATE.ACTION.STATUS`, camelCase projected fields, zero JSON `null` values via `strip_nulls`, secret-checked via `tamma_secrets::guard::json_has_secret`):

```json
// Event type: FLOW.INTERRUPTION.RECORDED
// Indexed DCB tags: projectId, runId, workflowId, interruptionId, actor, action, scope
{
  "interruptionId": "019b2c1a-4f3e-7000-8000-000000000042",
  "projectId": "proj_acme_api",
  "actor": "user",
  "action": "stopped",            // "stopped" | "cancelled" | "skipped"
  "scope": "flow",                // "flow" | "step"
  "runId": "run_019b2c1a...",
  "workflowId": "new-project",
  "flowLabel": "New project check",
  "stageId": "hygiene_scan",
  "stepLabel": "Repository hygiene",
  "occurredAt": "2026-12-17T06:40:12Z",
  "occurredAtMs": 1797489612000,
  "reason": "in a hurry before standup", // omitted entirely if none given
  "leftUndone": {
    "remainingStages": [
      { "stageId": "hygiene_scan", "label": "Repository hygiene" },
      { "stageId": "report", "label": "Onboarding summary" }
    ],
    "localState": {
      "worktreePreserved": false,
      "uncommittedChanges": false,
      "unpushedBranch": false,
      "unfixedHygieneGaps": 2
    }
  }
}
```

When the user later resolves the follow-up (`continued` or `left_undone`):

```json
// Event type: FLOW.INTERRUPTION.RESOLVED
// Indexed DCB tags: projectId, interruptionId, runId, resolution
{
  "interruptionId": "019b2c1a-4f3e-7000-8000-000000000042",
  "projectId": "proj_acme_api",
  "runId": "run_019b2c1a...",
  "actor": "user",
  "resolution": "left_undone",    // "continued" | "left_undone"
  "resolvedAt": "2026-12-17T07:15:00Z",
  "resolvedAtMs": 1797491700000,
  "continuedRunId": "run_019b..." // present only when resolution == "continued"
}
```

#### Where It Is Stored

1. **Canonical append-only audit log (`tamma-store` DCB via transactional outbox):** `FLOW.INTERRUPTION.RECORDED` and `FLOW.INTERRUPTION.RESOLVED` are emitted via `crates/tamma-workflows/src/events.rs` (`ev(...).tag(...).emit_keyed(tx)`) and drained idempotently into `tamma-store` (`dcb_events` + `dcb_event_tags`).
2. **Local SQLite read projection (`flow_interruptions` table in `tamma-workflows`):** Updated in the **same SQLite transaction** as the outbox insert:
   ```sql
   CREATE TABLE IF NOT EXISTS flow_interruptions (
       interruption_id     TEXT PRIMARY KEY,
       project_id          TEXT NOT NULL,
       run_id              TEXT NOT NULL,
       workflow_id         TEXT NOT NULL,
       flow_label          TEXT NOT NULL,
       stage_id            TEXT NOT NULL,
       step_label          TEXT NOT NULL,
       actor               TEXT NOT NULL,
       action              TEXT NOT NULL, -- 'stopped' | 'cancelled' | 'skipped'
       scope               TEXT NOT NULL, -- 'flow' | 'step'
       reason              TEXT,          -- NULL when omitted
       left_undone_json    TEXT NOT NULL, -- remainingStages + localState
       stopped_head_oid    TEXT,          -- local-only pinned target_head_oid of the stopped check (never sent to Brain)
       status              TEXT NOT NULL, -- 'open' | 'continued' | 'left_undone'
       occurred_at_ms      INTEGER NOT NULL,
       last_prompted_at_ms INTEGER,       -- anti-nagging guard within a session
       resolved_at_ms      INTEGER
   );
   CREATE INDEX IF NOT EXISTS idx_flow_interruptions_open
       ON flow_interruptions (project_id, status, occurred_at_ms DESC);
   ```
   `reason` stays strictly on-device in Desktop SQLite / DCB.
3. **Closed-vocabulary Brain / Elsa `RunEvent` mirror:** On cancel, `SkipStep`, or declined wait, Brain records `run.interrupted` or `step.skipped` (`stage_id`, `action`, `reason_code`, `at_ms`—never free-text reasons or paths) and returns `remaining_stages` so Desktop populates `leftUndone.remainingStages`.

#### How the Orchestrator Reads and Acts on It

1. **Next chat turn (`orc.rs`):** Query `flow_interruptions WHERE project_id = ?1 AND status = 'open' ORDER BY occurred_at_ms DESC` (respecting `last_prompted_at_ms` so the Orchestrator doesn't nag on every message in the same session).
2. **Next flow start (`orc.rs`):** Read open rows for `project_id` and pass closed `OpenInterruptionRef[]` in `ClientStartFacts.open_interruptions`.
3. **Ask Continue vs. Leave it — NEVER auto-resume:** The Orchestrator asks the user in plain English (naming flow/step, timestamp, optional reason, and what remained undone) whether to **continue** or **leave it**. No timer, restart, chat turn, or trigger ever resumes an interrupted flow automatically.
4. **Resolution:** Choosing **Continue** emits `FLOW.INTERRUPTION.RESOLVED { resolution: "continued" }` and explicitly starts/resumes via Brain; choosing **Leave it** emits `FLOW.INTERRUPTION.RESOLVED { resolution: "left_undone" }` and suppresses future reminders.

---

## 5. The `new-project` Brain / Elsa Workflow Definition

Registered in `Tamma.ElsaServer/BrainCell/BrainCellBridgeService.cs` under `RootWorkflows["new-project"] = DesktopNewProjectWorkflow.WorkflowDefinitionId`, backed by `DesktopNewProjectPolicy.cs` and `RepoGitPolicy.cs`.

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
    PROJ_KIND -- Yes --> CHK_EVAL{"Command selection (Rule 4)"}
    CHK_EVAL -- "confirmed OR (unambiguous & pin_eligible & pin_intact)" --> CHK_AUTO["Narrate: auto-selected test/lint command"]
    CHK_AUTO --> HYG_GATE
    CHK_EVAL -- "missing OR ambiguous OR pin_broken" --> ASK_CHK["AwaitHuman: Pick/enter/skip test command"]
    ASK_CHK --> HYG_GATE

    HYG_GATE{"is_git_repo?"}
    HYG_GATE -- No --> REPORT
    HYG_GATE -- Yes --> HYG_SCAN["repo-hygiene step: HygieneAction(Scan)"]
    HYG_SCAN --> HYG_RES{"Hygiene outcome"}
    HYG_RES -- clean --> REPORT
    HYG_RES -- "secret-staged / secret-tracked / gaps-found" --> HYG_PROP["HygieneAction(Propose) -> builds local proposal + fingerprint"]
    HYG_PROP --> HYG_APPROVE["AwaitHuman: Approve fingerprinted proposal (Brain insists if secret)"]
    HYG_APPROVE -- "approved (records approved_fingerprint)" --> HYG_APPLY["HygieneAction(Apply) -> verifies fingerprint still matches"]
    HYG_APPLY -- "outcome: proposal-changed" --> HYG_PROP
    HYG_APPLY -- applied --> REPORT
    HYG_APPROVE -- "declined (confirmed skip)" --> REPORT

    REPORT["report: Narrate onboarding summary (no weekly schedule)"] --> DONE(["Complete"])
```

### Proposal Fingerprint Invariant & Hygiene Receipt Mapping (`repo_hygiene.rs:446-470`, `protocol.rs:506`, `tamma-brain-protocol/src/repo_hygiene.rs:306-336`, `BrainCellBridgeService.cs:370`, `RepoGitPolicy.cs:113-177`)

Every mutation path inside the `repo-hygiene` step—**including `secret-staged` and `secret-tracked` fixes**—MUST pass through `HygieneAction(Propose)` → `AwaitHuman` approval (recording `approved_fingerprint` locally in `repo_hygiene_proposals`) → `HygieneAction(Apply)`. Before modifying `.gitignore` or untracking files, `hygiene_apply` recomputes `fingerprint(&git, &repo, &row.proposal)` on disk.

Because `protocol.rs:420, 577` strips any `notes` string outside the `receipt_reason` allowlist, `tamma-brain-protocol/src/repo_hygiene.rs:314-319` rejects top-level hygiene fields on non-repo workflows (including `new-project`), and `BrainCellBridgeService.cs:370` only invokes `RepoGitPolicy.ReceiptJsonFor` (which reads top-level `receipt.Outcome` and currently coerces `NeedsRevision` to `"failed"`), standalone `repo-hygiene` and `new-project` share one closed outcome (`"proposal-changed"`) and one projection path across all 3 repos:

1. **Desktop (`crates/tamma-brain-client/src/protocol.rs:506`) & TammaBrain (`crates/tamma-brain-protocol/src/repo_hygiene.rs`):**
   - Add `"proposal-changed"` to `HYGIENE_STEPS` for `("repo-hygiene", "apply", &["applied", "skipped", "proposal-changed", "failed"])` (automatically allowlisting it in `receipt_reason()` and `HygieneReceipt::sanitize()`), add **`RepoOutcome::ProposalChanged`** to **`RepoStepId::Apply.outcomes()`** in `tamma-brain-protocol/src/repo_hygiene.rs`, and update `docs/spec/REPO-HYGIENE-CONTRACT.md`.
   - **Nested `StepReceipt.hygiene` validation & status-only failure exception for `new-project` (`tamma-brain-protocol/src/repo_hygiene.rs:306-336`):** Keep rejecting top-level hygiene fields (`r.outcome`, `r.counts`, `r.rules_added`, `r.files_untracked`) on non-repo workflows (lines 314-319) and keep rejecting `notes` on standalone repo workflows (lines 328-333). Add **`check_nested_hygiene(workflow_id, stage_id, r)`** alongside `check_step_receipt`:
     - **Status-only failure exception (checked BEFORE nested extraction):** When `workflow_id == "new-project"`, `stage_id` is a hygiene stage (`"hygiene_scan"`, `"hygiene_propose"`, `"hygiene_apply"`), `r.status == ReceiptStatus::Failed`, `r.hygiene.is_none()`, and top-level hygiene fields are all `None` → accept (`Ok(())`). This lets all three stages (including `hygiene_propose`, where `RepoStepId::Propose.outcomes()` at `repo_hygiene.rs:147` has no `Failed` variant, and any stage where a count exceeds `MAX_HYGIENE_COUNT` so `RepoHygieneReceiptWire` at `repo_hygiene.rs:258-266` cannot serialize) fail closed cleanly.
     - Otherwise, when `r.hygiene` is `Some(h)`: permit it **only** when `workflow_id == "new-project"` AND `stage_id` maps to a hygiene step (`"hygiene_scan"` → `RepoStepId::HygieneCheck`, `"hygiene_propose"` → `RepoStepId::Propose`, `"hygiene_apply"` → `RepoStepId::Apply`); reject on any other workflow or stage (and reject non-`Failed` hygiene-stage receipts where `r.hygiene.is_none()`).
     - Enforce `h.workflow_id == RepoWorkflowId::RepoHygiene`, `h.step_id == mapped_step`, `RepoWorkflowId::RepoHygiene.accepts(mapped_step, h.outcome)` (including `RepoOutcome::ProposalChanged` for `RepoStepId::Apply`), all counts `<= MAX_HYGIENE_COUNT`, `deny_unknown_fields`, and absence of top-level hygiene fields.
2. **Desktop (`crates/tamma-brain-client/src/protocol.rs:548-568, 636-678`, `crates/tamma-workflows/src/repo_hygiene.rs:469`, `crates/tamma-git/src/hygiene.rs:158`, `brain_exec.rs`):**
   - **Add optional top-level hygiene fields to Desktop's `StepReceipt` (`protocol.rs:636-678`):** Desktop's `StepReceipt` currently has none of `outcome`, `counts`, `rules_added`, or `files_untracked`. Add them as optional (`#[serde(default, skip_serializing_if = "Option::is_none")]`) fields mirroring `tamma-brain-protocol` and `BrainCellDtos.cs`, with `u32` count fields (`HygieneCounts.{secret, generated, local}: u32`, `rules_added: Option<u32>`, `files_untracked: Option<u32>`), used **exclusively** for standalone `repo-hygiene` / `git-commit-push` receipts.
   - **Enforce `MAX_HYGIENE_COUNT = 100_000` fail-closed on ALL five counts (both standalone and nested) with local-only reason:** Because Desktop's scanner keeps counting past `MAX_STORED_PATHS` (`crates/tamma-git/src/hygiene.rs:158`), TammaBrain's `HygieneCount` (`repo_hygiene.rs:157`) rejects any `u32 > 100_000`, and TammaBrain's `check_step_receipt` (`repo_hygiene.rs:328-333`) rejects `notes` on standalone repo workflows, Desktop checks all five values (`counts.secret`, `counts.generated`, `counts.local`, `rules_added`, `files_untracked`) against `<= MAX_HYGIENE_COUNT` (`100_000`) **before serialization** (and inside `HygieneReceipt::sanitize()`). If any value exceeds `100_000`:
     - Record `"hygiene.count_out_of_range"` **locally only** (Desktop tracing log / local DCB event—**never** in `StepReceipt.notes` or anywhere on the wire).
     - **Never** silently clamp.
     - Send a **plain status-only failure receipt**: `StepReceipt { status: ReceiptStatus::Failed, notes: None, outcome: None, counts: None, rules_added: None, files_untracked: None, hygiene: None, .. }`. For standalone `repo-hygiene` / `git-commit-push`, TammaBrain `check_step_receipt` accepts this (`notes: None`, `outcome: None`) and Elsa `RepoGitPolicy.ReceiptJsonFor` → `ReadReceipt` maps `ReceiptStatus.Failed` to `RepoGitReceipt("failed")`; for `new-project`, the status-only failure exception above accepts it and projects it to `RepoGitReceipt("failed")`.
   - **Normalize `HygieneReceipt.run_id` before serialization (`protocol.rs:548-568`):** Desktop's `HygieneReceipt` accepts `wf-<UUIDv7>` locally, whereas TammaBrain's `RepoRunId` (`tamma-brain-protocol/src/repo_hygiene.rs:219-232`) requires a bare 36-char canonical UUIDv7. Strip any leading `"wf-"` prefix (and validate canonical 36-char UUIDv7) in `HygieneReceipt::sanitize()` and via a wire serializer on `HygieneReceipt.run_id` before serialization so nested `StepReceipt.hygiene` always carries a bare UUIDv7 and deserializes cleanly into `RepoHygieneReceipt`.
   - On fingerprint mismatch, return `outcome: "proposal-changed"` with `ReceiptStatus::NeedsRevision`, never `outcome: "failed"`.
   - On standalone `repo-hygiene` runs, populate the new optional top-level hygiene fields (`outcome`, `counts`, `rules_added`, `files_untracked`) and leave `hygiene: None`; on `new-project` hygiene stages (`hygiene_scan`, `hygiene_propose`, `hygiene_apply`), leave top-level hygiene fields `None` and populate nested `StepReceipt.hygiene: Some(HygieneReceipt)` (with normalized bare UUIDv7 `run_id` and bounded `u32` counts).
3. **Brain / Elsa (`BrainCellBridgeService.cs:370`, `RepoGitPolicy.cs:113-177`, `DesktopNewProjectPolicy.cs`):**
   - Factor `RepoGitPolicy.ReceiptJsonFor` (`RepoGitPolicy.cs:113-143`) into a shared **`RepoGitPolicy.ProjectHygieneReceipt(string repoStep, ReceiptStatus status, ActionOutcome? actionOutcome, string? outcome, IDictionary<string, int>? counts, int? rulesAdded, int? filesUntracked)`**:
     - Match `(Apply, "proposal-changed") when status == ReceiptStatus.NeedsRevision => outcome` **before** the `_ when status != ReceiptStatus.Succeeded => "failed"` arm, and serialize `status = "needs_revision"` (not `"failed"` or `"succeeded"`) for `"proposal-changed"`.
     - Standalone `RepoGitPolicy.ReceiptJsonFor` reads top-level `receipt.Outcome`/`Counts`/`RulesAdded`/`FilesUntracked` and calls `ProjectHygieneReceipt` (accepting a plain `ReceiptStatus.Failed` with null outcome/counts and producing `{"status":"failed","outcome":"failed","counts":{}}`).
   - In **`BrainCellBridgeService.cs:370`**, add a `new-project` branch: `DesktopNewProjectPolicy.WorkflowId => DesktopNewProjectPolicy.ReceiptJsonFor(directive.StageId!, request.Receipt)`.
   - For `new-project` hygiene stages (`hygiene_scan` → `HygieneCheck`, `hygiene_propose` → `Propose`, `hygiene_apply` → `Apply`), **`DesktopNewProjectPolicy.ReceiptJsonFor`**:
     - **Checks the status-only failure exception BEFORE extracting `request.Receipt.Hygiene`:** when `request.Receipt.Status == ReceiptStatus.Failed && request.Receipt.Hygiene is null`, calls `RepoGitPolicy.ProjectHygieneReceipt(mappedStep, ReceiptStatus.Failed, request.Receipt.ActionOutcome, null, null, null, null)` → serializes `{"status":"failed","outcome":"failed","counts":{}}` → parsed by `RepoGitPolicy.ReadReceipt` as `new RepoGitReceipt("failed")`.
     - Otherwise, extracts nested **`request.Receipt.Hygiene`** (returning `null` → HTTP 400 `invalid_receipt` if missing on a non-`Failed` receipt) and passes its fields + `request.Receipt.Status` + `request.Receipt.ActionOutcome` to **`RepoGitPolicy.ProjectHygieneReceipt`**, producing the exact flat JSON contract (`status`, `outcome`, `counts`, `rules_added`, `files_untracked`) that **`RepoGitPolicy.ReadReceipt` (`RepoGitPolicy.cs:150-177`)** reads.
   - In **`RepoGitPolicy.ReadReceipt` (`RepoGitPolicy.cs:150-177`)**: preserve `outcome == "proposal-changed"` when `status == "needs_revision"` (never coercing to `"failed"`).
   - In **`RepoGitPolicy.Advance` & `DesktopNewProjectPolicy`**: distinguish `"proposal-changed"` (loop cleanly back to `HygieneAction(Propose)`) from `"failed"` (escalate/fail).

---

## 6. Cross-Repo Rollout, Capability Gate & 3-Repo Integration Test

### Rollout Order & Capability Gate

1. **Phase 1 (`Tam-ma/tamma-brain`):** Protocol v3 DTOs, `PLAINTEXT_VERSION_V5` token extension (`FLAG_EXT_PROTOCOL_V3` + `FLAG_EXT_WAIT_ANSWER_STAYS_LOCAL`), `workflow_id` resolution sealing, preflight `Decision` on `StartRunResponse`, `NextStepResponse.remaining_stages` / `skipped_stage`, `proposal-changed` hygiene outcome, internal-to-public directive mapping, `desktop-work` receipt/privacy rules, and `/v1/triggers/*` + `/v1/workflows/intervene` routes.
2. **Phase 2 (`Tam-ma/tamma` — `apps/tamma-elsa`):** `BrainCellDtos.cs`, shared `BrainCellProtocolVersion` across bridge + all policies (`DesktopCyclePolicy`, `DesktopCodingPolicy`, `DesktopTriagePolicy`, etc.), `DesktopWorkWorkflow`, `DesktopNewProjectWorkflow`, `BrainCellWorkflowRouter`, `BrainCellTriggerService` (pull-triggered `repo_pulled` hygiene + `desktop_queued_work` / `desktop_pending_triggers` promotion in Desktop-cell Postgres), `RepoGitPolicy` `"proposal-changed"` handling, `InterveneAsync`, and fact-based gate evaluators—gated behind `BrainCellOptions.EnableFullV3`.
3. **Phase 3 (`Tam-ma/tamma-desktop`):** Mirror v3 DTOs, update `client.rs:827`, `driver.rs:671`, and `projection.ts:1399` (`brainWaitId`), wire narration envelope / multi-run targeting / Stop / Intervene / interruption events, implement separated test-command selection & explicit broken-pin/confinement refusal, remove hardcoded Full-mode flow logic, and enable `capabilities::FULL_V3` once end-to-end verification passes.

### Mandatory 3-Repo End-to-End Integration Test

Before enabling `capabilities::FULL_V3` by default, a live 3-repo integration test (Desktop `RemoteRunDriver` + `tamma-brain-server` gateway + `Tamma.ElsaServer` Desktop cell) must pass the full chain (aligned with gateway idempotency in `tamma-brain-server/src/routes.rs:664-690` and `tests/api_flow.rs:149-181`):
1. **Routed start:** `POST /v1/workflows/start { workflow_id: "auto", protocol_version: "v3", capabilities: ["full_v3", ...], client_facts }` → returns resolved `workflow_id: "desktop-work"` sealed in a v5 `run_token` (`FLAG_EXT_PROTOCOL_V3`) and first `StepDirective`.
2. **Step receipt + idempotency/cursor matrix:**
   - Submit step-1 factual receipt (`POST /v1/workflows/next-step`) → advances to step 2 / `AwaitHuman`.
   - **Identical replay:** Re-submit the exact same step-1 request (same `run_token`, `step_seq`, identical receipt body) → returns **cached HTTP 200** with `X-Tamma-Idempotent-Replay: true` without double-advancing Elsa.
   - **Conflicting receipt:** Re-submit step 1 (`same step_seq`) with a *different* receipt body → returns **HTTP 409 `Conflict`**.
   - **Stale cursor (`routes.rs:685-690`):** After advancing the run's high-water mark (e.g., to `step_seq >= 2` or past a wait/respond), submit an **uncached** `step_seq` below `high_water` (e.g., `step_seq = 0`, or an uncached sequence that yields `IdemOutcome::Miss`) → reaches `high_water >= req.step_seq` and returns **`StaleStep`** without corrupting Elsa state.
3. **Human wait + mid-run intervention:** Answer `AwaitHuman` via `/v1/workflows/respond` (preserving v5 `FLAG_EXT_PROTOCOL_V3`, enforcing `FLAG_EXT_WAIT_ANSWER_STAYS_LOCAL` privacy, and returning `remaining_stages` on skip/decline), then send `/v1/workflows/intervene` mid-run (`SkipStep`) → Brain adapts and returns `remaining_stages`, Desktop records `FLOW.INTERRUPTION.RECORDED`.
4. **Completion:** Final `DoneFacts` receipt → Brain emits `Decision::Complete` (not overruled by Desktop) → run ends `completed` with full `projection.ts` chat envelope emitted.

---

## 7. Owner Decisions (Lawh)

1. **Local autonomy dial (Audit Rows 15–16) — DECIDED (Owner, 2026-12-17, Lawh): Brain decides ask-or-run per step.**
   - Desktop only reports the user's `autonomy_dial` setting (`ClientStartFacts.autonomy_dial`, plus `StepReceipt.autonomy_dial` if changed mid-run). There is **no local floor and no local dial check in Full mode** (Desktop enforces only hard execution-safety limits: sandbox confinement, pin integrity, and secret-push refusal). Brain computes ask vs. run for every step and emits `AwaitHuman` whenever confirmation is needed.
2. **Ongoing `repo-hygiene` trigger (Audit Row 22) — DECIDED (Owner, 2026-12-17, Lawh: "smarter than weekly, on pull"):**
   - Remove the weekly `repo-hygiene` cron schedule completely (no Desktop cron, no Brain cron, and no "enable weekly checks?" prompt during `new-project`).
   - Instead, ongoing `repo-hygiene` is triggered by pulls (`TriggerKind::RepoPulled` with closed `PullFacts`: `source`, `commits_received`, `files_changed`, `ignore_files_changed`, `hygiene_relevant_files_changed`, `tracked_files_added`, `hygiene_seq` — zero paths) whenever the local branch receives new commits from a pull (user, IDE, or Tamma) OR on project open when commits arrived while Desktop was closed. Brain decides whether a hygiene run is needed (skipping irrelevant pulls, collapsing rapid pulls, never overlapping an active check) and narrates it whenever it runs.
