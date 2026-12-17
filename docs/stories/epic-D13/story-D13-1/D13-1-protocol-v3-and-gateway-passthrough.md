# Story D13-1: Protocol v3 DTOs, Capability Negotiation & Gateway Passthrough

**Status:** drafted · **Priority:** P0 · **Audit Rows:** Foundation (enables rows 1–49) · **Est. Effort:** 4–6 days

## User Story

As a **Tamma platform engineer**,  
I want a versioned, strictly typed Protocol v3 contract across Desktop, the TammaBrain gateway, and Elsa Brain cells,  
So that Brain can drive all Full-mode flow decisions, triggers, narration, and interventions without breaking v1/v2 clients or Lite seats, and without leaking source code or paths on the wire.

## Scope

### TammaBrain (`Tam-ma/tamma-brain`)
- `crates/tamma-brain-protocol/src/v1.rs` (and exported `schemas/v1/*.json`):
  - Add `PROTOCOL_VERSION_V3 = "v3"`, new `paths` (`TRIGGERS_FIRE`, `TRIGGERS_PENDING`, `INTERVENE`), and capability constants (`full_v3`, `narration`, `intervene`, `done_facts`, `project_probe`, `new_project`).
  - Add optional v3 fields (`#[serde(default, skip_serializing_if = "Option::is_none")]`) on `StartRunRequest` (`client_facts`), `StepDirective` (`step_kind`, `narration`, `timeout_ms`, `poll_interval_ms`, `retry_policy`, `approval_policy`, `output_schema`), `AwaitHumanDirective` (`allow_auto_answer`, `insistence`, `narration`, `poll_interval_ms`), `RespondRequest` (`insist_acknowledged`), `StepReceipt` (`project_facts`, `check_facts`, `check_results`, `done_checks`, `premerge_facts`, `hygiene`, `review_verdict_present`, `unsupported_tools`, `interrupted`, `timed_out`, `attempts_used`), and `RunSummary` (`assumption_reason`, `narration`).
  - Extend `ExactCall` with `ProjectProbe`, `HygieneAction`, `DoneFacts`, `TrackerAction`, plus `CheckSpec` on `VerifyGate`, `base_ref`/`allow_detached` on `GitAction`, and `timeout_ms` on `ProviderTurn`.
  - Add `FireTriggerRequest`, `TriggerDecision`, `PendingTriggersRequest`/`Response`, `InterveneRequest`/`Response`, and `event_kind` constants (`narration`, `intervention.applied`, `insist.acknowledged`).
  - Enforce bounds & closed-vocabulary validators (`InsistencePolicy.max_pushbacks <= 1`, closed enums on all fact structs, `deny_unknown_fields` on all request/fact structs).
- `crates/tamma-brain-server/src/routes.rs` & `backend.rs`:
  - Map `POST /v1/triggers/fire`, `POST /v1/triggers/pending`, and `POST /v1/workflows/intervene` behind existing DPoP + seat-tier auth, AEAD `run_token` sealing/unsealing, and HMAC-signed forwarding to Elsa cells.
  - Pass all new v3 fields through transparently (like PR #43) while keeping `tamma-brain-lite` routing untouched.

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- `src/Tamma.ElsaServer/BrainCell/BrainCellDtos.cs`: Mirror every new Rust DTO, enum, and `BrainCellCapabilities` constant with exact snake_case wire compatibility.
- `src/Tamma.ElsaServer/Endpoints/BrainCellEndpoints.cs`: Map signed `/internal/brain/v1/triggers/fire`, `/internal/brain/v1/triggers/pending`, and `/internal/brain/v1/workflows/intervene` endpoints with `BrainCellAuthFilter` + `BrainCellCallerCheck`.

### Desktop (`Tam-ma/tamma-desktop`)
- `crates/tamma-brain-client/src/protocol.rs`: Mirror every v3 DTO, route constant, capability constant, and redaction/scrubbing rule (`InterveneRequest.instruction` uses `scrub_answer`; `Debug` never prints `instruction` or `compiled_brief`).
- `crates/tamma-brain-client/src/client.rs`: Negotiate `x-tamma-protocol-version: v3` + advertise Full-mode capabilities when `Engine::Full` is active; keep v2 negotiation for `Engine::Lite`. Add client methods `fire_trigger`, `pending_triggers`, and `intervene`.

## Architectural Context

Follow [Architecture §2](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#2-wire-protocol-changes-cratestamma-brain-clientsrcprotocolrs).

## Acceptance Criteria

1. **D13-1.AC1 · Wire parity across all 3 repos.** JSON fixtures serialized by Rust (`tamma-brain-protocol` & `tamma-brain-client`) deserialize cleanly in C# (`Tamma.ElsaServer/BrainCell/BrainCellDtos.cs`) and vice versa for every new v3 request, directive, receipt, trigger, and intervention DTO.
2. **D13-1.AC2 · Zero-leak privacy enforcement.** Unknown fields on fact structs (`ProjectFacts`, `ProjectCheckFacts`, `CheckResultFact`, `DoneCheckFact`, `PreMergeFacts`) are rejected (`deny_unknown_fields`). Pasted credentials and home-directory paths in `InterveneRequest.instruction` are scrubbed identically to `RespondRequest.answer`. `Debug` never prints directive briefs or intervention instructions.
3. **D13-1.AC3 · Insistence protocol cap.** `InsistencePolicy.max_pushbacks > 1` is rejected by schema/protocol validation on both gateway and Desktop.
4. **D13-1.AC4 · Gateway passthrough & auth.** `/v1/triggers/fire`, `/v1/triggers/pending`, and `/v1/workflows/intervene` require valid DPoP + seat token, forward over HMAC-signed `/internal/brain/v1/*`, and reject free-tier/Lite tokens cleanly.
5. **D13-1.AC5 · Backward compatibility.** Existing v1 and v2 requests without v3 fields continue working unchanged across Gateway, Elsa, and `tamma-brain-lite`.

## Tests

- **TammaBrain unit & schema tests:** `crates/tamma-brain-protocol/tests/passthrough.rs` and `schemas.rs` extended with v3 fixtures, `max_pushbacks` bound checks, and `deny_unknown_fields` negative tests; `crates/tamma-brain-server/tests/elsa_cells.rs` covering `/v1/triggers/*` and `/v1/workflows/intervene` passthrough and DPoP/HMAC verification.
- **Elsa wire format tests:** `BrainCellWireFormatTests` in `apps/tamma-elsa/tests/` verifying round-trip serialization of every new C# DTO against Rust fixtures, plus endpoint auth filter tests for the 3 new `/internal/brain/v1/*` routes.
- **Desktop unit tests:** `crates/tamma-brain-client/src/protocol.rs` tests verifying scrubbing on `InterveneRequest`, `Debug` redaction, `capabilities` advertisement on `Engine::Full` vs `Engine::Lite`, and omission of absent v3 optional fields.

## Dependencies

- None (first story in Epic D13).
