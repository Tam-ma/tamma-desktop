# Story D14-1: Protocol v3 Plumbing, Token Claims & Gateway Mapping

**Status:** drafted · **Priority:** P0 · **Audit Rows:** Foundation (enables rows 1–49) · **Est. Effort:** 5–7 days

## User Story

As a **Tamma platform engineer**,  
I want full Protocol v3 plumbing—DTOs, token claim flags, directive reconstruction, internal-to-public mapping, preflight `AwaitHuman` on start, and version handling across Desktop, Gateway, and Elsa,  
So that Brain can drive Full-mode flows end to end behind the `full_v3` capability gate without breaking v1/v2 clients or Lite seats.

## Scope

### TammaBrain (`Tam-ma/tamma-brain`)
- **`crates/tamma-brain-protocol/src/v1.rs` & `schemas/v1/*.json`:**
  - Add `PROTOCOL_VERSION_V3 = "v3"`, routes (`TRIGGERS_FIRE`, `TRIGGERS_PENDING`, `INTERVENE`), and capability constants (`full_v3`, `narration`, `intervene`, `done_facts`, `project_probe`, `new_project`).
  - Add optional v3 fields (`#[serde(default, skip_serializing_if = "Option::is_none")]`) on `StartRunRequest` (`client_facts`, deriving `PartialEq` without `Eq` due to `ProviderOffer` float weights), `StartRunResponse` (`workflow_id`, `decision`, `narration`, optional `directive`), `NextStepResponse` (`remaining_stages`, `skipped_stage`, `narration` — returned by both `/next-step` and `/respond`), `StepDirective` (`step_kind`, `narration`, `timeout_ms`, `poll_interval_ms`, `retry_policy`, `approval_policy` with `StepApprovalMode::{Auto, AlwaysAsk}`, `output_schema`), `AwaitHumanDirective` (`allow_auto_answer`, `answer_stays_local`, `insistence`, `narration`, `poll_interval_ms`), `HaltReason` (`remaining_stages`), `StepReceipt` (`project_facts`, `check_facts`, `check_results`, `done_checks`, `premerge_facts`, `hygiene`, `review_verdict`, `unsupported_tools`, `interrupted`, `timed_out`, `attempts_used`, `autonomy_dial`), and `RunSummary` (`assumption_reason`, `narration`).
  - Derive `Default` on `ImportanceLevel` (`#[default] Normal`).
  - Extend `ExactCall` (`ProjectProbe`, `HygieneAction`, `DoneFacts`, `TrackerAction`, `CheckSpec` on `VerifyGate`, `base_ref`/`allow_detached` on `GitAction`, `timeout_ms` on `ProviderTurn`).
  - Add `FireTriggerRequest` (with `trigger_fire_id`, `queue_id`, and `pull_facts: Option<PullFacts>` allowed only when `trigger == TriggerKind::RepoPulled`), `TriggerKind::{ProjectAdded, ProjectOpened, ProjectRemoved, RepoPulled, IssueQueued, ManualProjectCheck, QueuedWorkReady}`, `PullSource::{LivePull, OnProjectOpen}`, `PullFacts` (closed counts/booleans only, `deny_unknown_fields`, zero paths), `TriggerDecision::{StartRun, AttachExisting, Queued, Deferred, NoOp}`, `PendingTriggersRequest`/`Response` (`PendingTriggerKind::QueuedWork` on `DueTrigger`), `InterveneRequest`/`Response`, `ReviewVerdict` (`Approved | ChangesRequested | NeedsDiscussion | Rejected | Unclear`), `OpenInterruptionRef`, `StageRef`, closed hygiene apply outcome **`RepoOutcome::ProposalChanged`** (`"proposal-changed"`) in `RepoStepId::Apply.outcomes()` + **`check_nested_hygiene`** for `new-project`'s nested `StepReceipt.hygiene` (with the status-only `ReceiptStatus::Failed`, `hygiene: None` exception checked before nested extraction, while keeping top-level hygiene fields and `notes` rejected per `tamma-brain-protocol/src/repo_hygiene.rs:306-336`) and `HYGIENE_STEPS` (`protocol.rs:506`), receipt reasons `"verify_gate.pin_broken"` / `"verify_gate.confinement_failed"`, and `event_kind` constants (`narration`, `intervention.applied`, `insist.acknowledged`, `run.interrupted`, `step.skipped`).
- **`crates/tamma-brain-core/src/token.rs:25-65, 370-535`:**
  - Because `RunClaims.flags` is a `u8` with all 8 bits allocated (`FLAG_TERMINAL`..`FLAG_WAIT_EXPIRED`), add **`PLAINTEXT_VERSION_V5 = 5`** (preserving v1..v4 decoders for rolling deploys) appending `total_steps: u32` + `flags_ext: u16` (`FLAG_EXT_PROTOCOL_V3`, `FLAG_EXT_WAIT_ANSWER_STAYS_LOCAL`, `FLAG_EXT_FULL_V3_CAP`).
  - Add `flags_ext: u16` on `RunClaims`, `is_v3()`, `is_v2_or_higher()`, `wait_answer_stays_local()`, and updated `protocol_version()`.
- **`crates/tamma-brain-server/src/backend.rs` & `routes.rs`:**
  - Negotiation (`backend.rs:1393-1423`): accept `"v3"` alongside `"v1"`/`"v2"`, permit `run_context` on both v2 and v3, gate v3 features on `capabilities::FULL_V3`.
  - Resolved `workflow_id` sealing (`backend.rs:1445-1461`): validate and seal Elsa's returned resolved `workflow_id` (never `"auto"`) into `RunClaims.workflow_id` and return it in `StartRunResponse.workflow_id`.
  - Preflight `AwaitHuman` on start (`backend.rs:1443`): allow v3 start responses to carry `InternalCellDecision::AwaitHuman` (sealing v5 `FLAG_AWAITING_HUMAN` + `FLAG_EXT_PROTOCOL_V3` + optional `FLAG_EXT_WAIT_ANSWER_STAYS_LOCAL` + `pending_wait`) as well as `Execute`, `Halt`, or `Complete`, while v1/v2 still require `Execute`.
  - Preserve `FLAG_EXT_PROTOCOL_V3` across every re-sealed `RunClaims` on `NextStep`, `AwaitHuman`, `Respond`, `Intervene`, and `SpawnSubWorkflows` child tokens (and clear `FLAG_EXT_WAIT_ANSWER_STAYS_LOCAL` when leaving a wait).
  - Directive reconstruction & internal-to-public mapping (`backend.rs:989+`): map every v3 field from `InternalStep` → `DirectiveParts` → `finalize_directive()` → `StepDirective` (including new fields in `directive_hash`), plus `InternalAwaitHuman`, `InternalHaltReason`, `InternalCompleteBody`, and `NextStepResponse.remaining_stages` / `skipped_stage` / `narration`.
  - Map `POST /v1/triggers/fire`, `POST /v1/triggers/pending`, and `POST /v1/workflows/intervene` behind DPoP + seat-tier auth and HMAC-signed cell forwarding.

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- `BrainCellDtos.cs`: Mirror every new Rust DTO, enum, and capability constant, including `InternalCellDirectiveResponse.WorkflowId`, `InternalAwaitHuman.AnswerStaysLocal`, and nested `StepReceipt.Hygiene` (`HygieneReceiptDto`).
- `BrainCellProtocolVersion` + `BrainCellBridgeService.cs:232-265` + all Elsa policies: Replace every exact `== "v2"` normalization and `IsV2` check across `BrainCellBridgeService.cs:232-265`, `DesktopCyclePolicy.cs:283` (`Initial` & `DesktopCycleState.IsV2`), `DesktopCodingPolicy.cs:358` (`Initial` & `DesktopCodingState.IsV2`), `DesktopTriagePolicy.cs:117` (`Initial` & `DesktopTriageState.IsV2`), `DesktopRequirementsPolicy`, `DesktopDebugPolicy`, and `RepoGitPolicy` with shared `BrainCellProtocolVersion.Normalize` / `IsAtLeastV2` / `IsAtLeastV3` so `"v3"` never silently downgrades to `"v1"`; gate v3-only behavior on `BrainCellOptions.EnableFullV3`.
- `BrainCellEndpoints.cs`: Map signed `/internal/brain/v1/triggers/fire`, `/internal/brain/v1/triggers/pending`, and `/internal/brain/v1/workflows/intervene`.

### Desktop (`Tam-ma/tamma-desktop`)
- `crates/tamma-brain-client/src/protocol.rs`: Mirror every v3 DTO, route, capability, and redaction rule (`InterveneRequest.instruction` uses `scrub_answer`; `Debug` never prints `instruction` or `compiled_brief`). Add optional top-level hygiene fields (`outcome`, `counts`, `rules_added`, `files_untracked`) to Desktop's `StepReceipt` (`protocol.rs:636-678`, populated for standalone `repo-hygiene` / `git-commit-push` receipts only), narrow all five hygiene counts (`counts.secret`, `counts.generated`, `counts.local`, `rules_added`, `files_untracked`) to `u32` bounded by `MAX_HYGIENE_COUNT = 100_000` (matching TammaBrain `HygieneCount`, `repo_hygiene.rs:157`)—on overflow, record `"hygiene.count_out_of_range"` **locally only** (Desktop log/event, never in `StepReceipt.notes` or wire `receipt_reason`) and send a plain status-only `ReceiptStatus::Failed` receipt with `notes: None` and no hygiene fields (never silently clamping)—and normalize `HygieneReceipt.run_id` (`protocol.rs:548-568`) by stripping any leading `"wf-"` prefix before wire serialization so nested `StepReceipt.hygiene` always carries a bare 36-char canonical UUIDv7 matching TammaBrain's `RepoRunId` (`repo_hygiene.rs:219-232`).
- `crates/tamma-brain-client/src/client.rs:827`: Accept `PROTOCOL_VERSION_V2 | PROTOCOL_VERSION_V3` with `run_context`; validate v3 `StartRunResponse` (`workflow_id`, `decision`, optional `directive`); negotiate v3 + `full_v3` capability behind rollout gate on `Engine::Full` while keeping `Engine::Lite` on v2.
- `crates/tamma-brain-client/src/driver.rs:671`: Persist `resp.workflow_id` (resolved ID) instead of `req.workflow_id`, and handle `StartRunResponse.decision == Some(Decision::AwaitHuman(_))` cleanly on start.

## Architectural Context

Follow [Architecture §2](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#2-protocol-v3-plumbing-and-wire-changes).

## Acceptance Criteria

1. **D14-1.AC1 · Wire parity & compile-clean types.** JSON fixtures round-trip identically between Rust (`tamma-brain-protocol`, `tamma-brain-client`) and C# (`BrainCellDtos.cs`); `ImportanceLevel` defaults to `Normal`; `ClientStartFacts` / `StartRunRequest` / `FireTriggerRequest` compile cleanly alongside `ProviderOffer`.
2. **D14-1.AC2 · Backward-compatible v5 token claims & directive reconstruction.** `PLAINTEXT_VERSION_V5` seals `flags_ext` (`FLAG_EXT_PROTOCOL_V3`, `FLAG_EXT_WAIT_ANSWER_STAYS_LOCAL`, `FLAG_EXT_FULL_V3_CAP`) without colliding with `flags: u8`, decodes v1..v4 tokens seamlessly, and preserves `FLAG_EXT_PROTOCOL_V3` across `AwaitHuman`, `Respond`, `Intervene`, and `SpawnSubWorkflows` child tokens; `finalize_directive()` maps and hashes all v3 `StepDirective` fields; `StartRunResponse.workflow_id` is sealed into `RunClaims` and persisted in Desktop's `BrainStore`.
3. **D14-1.AC3 · Preflight `AwaitHuman` at start.** A v3 start returning `InternalCellDecision::AwaitHuman` seals v5 `FLAG_AWAITING_HUMAN` + `FLAG_EXT_PROTOCOL_V3` + `pending_wait` in `RunClaims` and pauses Desktop cleanly without a dummy step; v1/v2 starts still enforce `Execute`.
4. **D14-1.AC4 · Elsa bridge, policy init, and Desktop version validation.** `client.rs:827` accepts `run_context` on v2 and v3; `BrainCellBridgeService.cs:232-265`, `DesktopCyclePolicy.cs:283`, `DesktopCodingPolicy.cs:358`, `DesktopTriagePolicy.cs:117`, and every `IsV2` check treat `"v3"` as `>= v2` and retain `"v3"` in Elsa state.
5. **D14-1.AC5 · Privacy & backward compatibility.** `deny_unknown_fields` rejects extra fields on all fact structs; `InterveneRequest.instruction` is scrubbed; existing v1/v2 and `Engine::Lite` suites pass unchanged; v3 activation stays behind `capabilities::FULL_V3` + `BrainCellOptions.EnableFullV3`.

## Tests

- **TammaBrain tests:** `token.rs` unit tests for `PLAINTEXT_VERSION_V5` (`FLAG_EXT_PROTOCOL_V3`, `FLAG_EXT_WAIT_ANSWER_STAYS_LOCAL`) round-trip across waits/children plus backward decode of v1..v4 tokens; `backend.rs` tests for v3 negotiation, resolved `workflow_id` sealing, preflight `AwaitHuman` on start, `directive_hash` sensitivity to v3 fields, and `/v1/triggers/*` + `/v1/workflows/intervene` passthrough; `passthrough.rs` and `schemas.rs` v3 fixtures.
- **Elsa tests:** `BrainCellWireFormatTests` for every new C# DTO; `BrainCellProtocolVersionTests` verifying `"v3"` passes `BrainCellBridgeService`, `DesktopCyclePolicy.Initial`, `DesktopCodingPolicy.Initial`, `DesktopTriagePolicy.Initial`, and every `IsAtLeastV2` check without downgrading to `"v1"`; endpoint auth filter tests for the 3 new routes.
- **Desktop tests:** `protocol.rs` scrubbing/redaction/Default tests, plus round-trip and bound tests verifying (a) `HygieneReceipt` constructed with `"wf-<uuidv7>"` strips `"wf-"` to a bare 36-char UUIDv7 on wire serialization (matching TammaBrain `RepoRunId`), (b) optional top-level `StepReceipt.{outcome, counts, rules_added, files_untracked}` serialize only when set, and (c) any of the five hygiene counts exceeding `MAX_HYGIENE_COUNT` (`100_000`) logs `"hygiene.count_out_of_range"` locally only and emits a plain status-only `ReceiptStatus::Failed` receipt with `notes: None` and zero hygiene fields (never clamped, never sending `notes` on the wire); `client.rs` validation tests for `run_context` on v2 vs v3; `driver.rs` tests verifying resolved `workflow_id` persistence and preflight `AwaitHuman` handling on start.

## Dependencies

- None (first story in Epic D14).
