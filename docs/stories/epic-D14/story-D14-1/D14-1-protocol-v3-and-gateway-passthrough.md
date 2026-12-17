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
  - Add optional v3 fields (`#[serde(default, skip_serializing_if = "Option::is_none")]`) on `StartRunRequest` (`client_facts`, deriving `PartialEq` without `Eq` due to `ProviderOffer` float weights), `StartRunResponse` (`workflow_id`, `decision`, `narration`, optional `directive`), `StepDirective` (`step_kind`, `narration`, `timeout_ms`, `poll_interval_ms`, `retry_policy`, `approval_policy`, `output_schema`), `AwaitHumanDirective` (`allow_auto_answer`, `answer_stays_local`, `insistence`, `narration`, `poll_interval_ms`), `HaltReason` (`remaining_stages`), `StepReceipt` (`project_facts`, `check_facts`, `check_results`, `done_checks`, `premerge_facts`, `hygiene`, `review_verdict`, `unsupported_tools`, `interrupted`, `timed_out`, `attempts_used`), and `RunSummary` (`assumption_reason`, `narration`).
  - Derive `Default` on `ImportanceLevel` (`#[default] Normal`).
  - Extend `ExactCall` (`ProjectProbe`, `HygieneAction`, `DoneFacts`, `TrackerAction`, `CheckSpec` on `VerifyGate`, `base_ref`/`allow_detached` on `GitAction`, `timeout_ms` on `ProviderTurn`).
  - Add `FireTriggerRequest`, `TriggerDecision::{StartRun, AttachExisting, Queued, Deferred, NoOp}`, `PendingTriggersRequest`/`Response`, `InterveneRequest`/`Response`, `ReviewVerdict`, `OpenInterruptionRef`, `StageRef`, and `event_kind` constants (`narration`, `intervention.applied`, `insist.acknowledged`, `run.interrupted`, `step.skipped`).
- **`crates/tamma-brain-core/src/token.rs:153-163`:**
  - Add `FLAG_PROTOCOL_V3` bit to `RunClaims.flags`, plus `is_v3()`, `is_v2_or_higher()`, and updated `protocol_version()` returning `"v3"`.
- **`crates/tamma-brain-server/src/backend.rs` & `routes.rs`:**
  - Negotiation (`backend.rs:1393-1423`): accept `"v3"` alongside `"v1"`/`"v2"`, permit `run_context` on both v2 and v3, gate v3 features on `capabilities::FULL_V3`.
  - Resolved `workflow_id` sealing (`backend.rs:1445-1461`): validate and seal Elsa's returned resolved `workflow_id` (never `"auto"`) into `RunClaims.workflow_id` and return it in `StartRunResponse.workflow_id`.
  - Preflight `AwaitHuman` on start (`backend.rs:1443`): allow v3 start responses to carry `InternalCellDecision::AwaitHuman` (sealing `FLAG_PROTOCOL_V3 | FLAG_AWAITING_HUMAN` + `pending_wait` in `RunClaims`) as well as `Execute`, `Halt`, or `Complete`, while v1/v2 still require `Execute`.
  - Preserve `FLAG_PROTOCOL_V3` across every re-sealed `RunClaims` on `NextStep`, `AwaitHuman`, `Respond`, `Intervene`, and `SpawnSubWorkflows` child tokens.
  - Directive reconstruction & internal-to-public mapping (`backend.rs:989+`): map every v3 field from `InternalStep` → `DirectiveParts` → `finalize_directive()` → `StepDirective` (including new fields in `directive_hash`), plus `InternalAwaitHuman`, `InternalHaltReason`, and `InternalCompleteBody`.
  - Map `POST /v1/triggers/fire`, `POST /v1/triggers/pending`, and `POST /v1/workflows/intervene` behind DPoP + seat-tier auth and HMAC-signed cell forwarding.

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- `BrainCellDtos.cs`: Mirror every new Rust DTO, enum, and capability constant, including `InternalCellDirectiveResponse.WorkflowId` and `InternalAwaitHuman.AnswerStaysLocal`.
- `BrainCellBridgeService.cs:232-265`: Replace exact `== "v2"` checks with ordered `ProtocolVersionLevel` (`V1 < V2 < V3`) so `"v3"` satisfies `>= V2` workflows (`DesktopOnlyRoots`, `RepoGitPolicy`) and persists `"v3"` in Elsa state; gate v3-only behavior on `BrainCellOptions.EnableFullV3`.
- `BrainCellEndpoints.cs`: Map signed `/internal/brain/v1/triggers/fire`, `/internal/brain/v1/triggers/pending`, and `/internal/brain/v1/workflows/intervene`.

### Desktop (`Tam-ma/tamma-desktop`)
- `crates/tamma-brain-client/src/protocol.rs`: Mirror every v3 DTO, route, capability, and redaction rule (`InterveneRequest.instruction` uses `scrub_answer`; `Debug` never prints `instruction` or `compiled_brief`).
- `crates/tamma-brain-client/src/client.rs:827`: Accept `PROTOCOL_VERSION_V2 | PROTOCOL_VERSION_V3` with `run_context`; validate v3 `StartRunResponse` (`workflow_id`, `decision`, optional `directive`); negotiate v3 + `full_v3` capability behind rollout gate on `Engine::Full` while keeping `Engine::Lite` on v2.
- `crates/tamma-brain-client/src/driver.rs:671`: Persist `resp.workflow_id` (resolved ID) instead of `req.workflow_id`, and handle `StartRunResponse.decision == Some(Decision::AwaitHuman(_))` cleanly on start.

## Architectural Context

Follow [Architecture §2](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#2-protocol-v3-plumbing-and-wire-changes).

## Acceptance Criteria

1. **D14-1.AC1 · Wire parity & compile-clean types.** JSON fixtures round-trip identically between Rust (`tamma-brain-protocol`, `tamma-brain-client`) and C# (`BrainCellDtos.cs`); `ImportanceLevel` defaults to `Normal`; `ClientStartFacts` / `StartRunRequest` / `FireTriggerRequest` compile cleanly alongside `ProviderOffer`.
2. **D14-1.AC2 · Token claims & directive reconstruction.** `FLAG_PROTOCOL_V3` is sealed on start and preserved across `AwaitHuman`, `Respond`, `Intervene`, and `SpawnSubWorkflows` child tokens; `finalize_directive()` maps and hashes all v3 `StepDirective` fields; `StartRunResponse.workflow_id` is sealed into `RunClaims` and persisted in Desktop's `BrainStore`.
3. **D14-1.AC3 · Preflight `AwaitHuman` at start.** A v3 start returning `InternalCellDecision::AwaitHuman` seals `FLAG_AWAITING_HUMAN` + `pending_wait` in `RunClaims` and pauses Desktop cleanly without a dummy step; v1/v2 starts still enforce `Execute`.
4. **D14-1.AC4 · Elsa & Desktop version validation.** `client.rs:827` accepts `run_context` on v2 and v3; `BrainCellBridgeService.cs:232-265` accepts `"v3"` for all v2-required workflows and retains `"v3"` in workflow state.
5. **D14-1.AC5 · Privacy & backward compatibility.** `deny_unknown_fields` rejects extra fields on all fact structs; `InterveneRequest.instruction` is scrubbed; existing v1/v2 and `Engine::Lite` suites pass unchanged; v3 activation stays behind `capabilities::FULL_V3` + `BrainCellOptions.EnableFullV3`.

## Tests

- **TammaBrain tests:** `token.rs` unit tests for `FLAG_PROTOCOL_V3` round-trip across waits and child claims; `backend.rs` tests for v3 negotiation, resolved `workflow_id` sealing, preflight `AwaitHuman` on start, `directive_hash` sensitivity to v3 fields, and `/v1/triggers/*` + `/v1/workflows/intervene` passthrough; `passthrough.rs` and `schemas.rs` v3 fixtures.
- **Elsa tests:** `BrainCellWireFormatTests` for every new C# DTO; `ProtocolVersionLevel` tests verifying `"v3"` passes v2-required root checks and persists `"v3"`; endpoint auth filter tests for the 3 new routes.
- **Desktop tests:** `protocol.rs` scrubbing/redaction/Default tests; `client.rs` validation tests for `run_context` on v2 vs v3; `driver.rs` tests verifying resolved `workflow_id` persistence and preflight `AwaitHuman` handling on start.

## Dependencies

- None (first story in Epic D14).
