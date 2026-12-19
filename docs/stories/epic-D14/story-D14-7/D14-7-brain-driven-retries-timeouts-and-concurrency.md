# Story D14-7: Brain-Driven Retries, Timeouts, Concurrency, Ask-or-Run & 3-Repo E2E

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 15, 16, 24, 26, 27, 28, 29, 30, 31, 38, 45 · **Est. Effort:** 6–8 days

## User Story

As a **Full-mode user running long or concurrent workflows**,  
I want Brain to own step retries, command timeouts, wait deadlines, polling cadence, run recovery, issue concurrency, and ask-or-run per step (using my reported autonomy dial setting with zero local dial checks in Full mode)—while Desktop performs only HTTP transport retries when Brain is unreachable and enables `full_v3` only after a real 3-repo integration test passes,  
So that Full-mode execution has zero hidden Desktop flow loops or local dial overrides and is verified end to end across Desktop, Gateway, and Elsa.

## Scope

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- **Per-step retry, timeout, and poll budgets (`DesktopCyclePolicy.cs`, `DesktopDebugPolicy.cs`, `DesktopCodingPolicy.cs`, `DesktopNewProjectPolicy.cs`):**
  - Emit `StepDirective.timeout_ms`, `poll_interval_ms`, and `retry_policy { max_retries, backoff_base_ms, backoff_max_ms, max_turn_resumes }` on every step directive.
  - Emit `AwaitHumanDirective.expires_at_ms` (`0` for explicit no deadline, or real epoch ms) and `poll_interval_ms`.
  - Evaluate `StepReceipt.timed_out`, `interrupted`, and `attempts_used` in workflow retry/escalation branches.
- **Seat-level concurrency & queued work promotion (`BrainCellTriggerService.cs` — Row 38):**
  - Enforce per-project and per-seat concurrency limits and issue queue ordering server-side using `desktop_queued_work` in the Desktop cell DB; return `TriggerDecision::Queued` / `Deferred` when full.
  - When an active run finishes (`Complete`/`Halt`/`Escalate`/`Cancel`), promote the next queued item from `desktop_queued_work` into a `pending` `desktop_pending_triggers` row (`kind = 'queued_work'`, carrying `queue_id` + `trigger_fire_id`) so Desktop receives it via `POST /v1/triggers/pending` (`PendingTriggerKind::QueuedWork`) and claims it idempotently via `POST /v1/triggers/fire { trigger: QueuedWorkReady, trigger_fire_id, queue_id }`.
- **Brain-decided ask-or-run per step (`StepDirective.approval_policy` — Rows 15–16, Owner decision 2026-12-17, Lawh):**
  - Explicitly validate `ClientStartFacts.autonomy_dial` and `StepReceipt.autonomy_dial` against `0..=100` (reject `101..=255` with HTTP 400 before Brain reads it; never clamp), then decide ask-or-run for every step (and Full-mode Orchestrator tool calls): emit `AwaitHuman` before any step that needs user confirmation, and emit `StepApprovalMode::Auto` on steps that run without asking.
- **Rollout gate:** Enable `BrainCellOptions.EnableFullV3` once D14-1..D14-7 pass the 3-repo integration suite.

### Desktop (`Tam-ma/tamma-desktop`) & Gateway (`Tam-ma/tamma-brain`)
- **Strict separation of transport retry vs. workflow retry & recovery (`crates/tamma-brain-client/src/driver.rs`, `crates/tammad/src/brain_exec.rs`, `crates/tamma-workflows/src/engine.rs` — Rows 24, 26, 27, 28, 29, 30, 31, 45):**
  - **Delete Desktop auto-restart completely (Row 24)** and delete synthetic `"expired"` status remapping (`brain_exec.rs:2164-2203`, Row 26). On `BRAIN.UNKNOWN_INSTANCE`, `RunTokenExpired`, `Halt`, or `Failed`, Desktop never starts a new Brain run on its own—it narrates the verbatim status/error to the user so they can explicitly start a new run if desired.
  - **Keep ONLY bounded HTTP transport retry in Desktop (Row 29):** Retry transient network/`503`/`429` errors when Brain is unreachable (reusing `client_request_id`, honouring `ApiErrorBody.retry_after_ms`), clearly separated in code and telemetry from workflow retries.
  - Read and execute Brain's `StepDirective.retry_policy` (falling back to `StepDirective.max_retries`) on retryable local step failures and interrupted turns, reporting `attempts_used` and `interrupted` (Rows 28, 31).
  - Replace hardcoded 15-min `CHECK_TIMEOUT` (`brain_exec.rs:95`, Row 30) and 10-min test timeout (`service.rs:86`, Row 31) with `StepDirective.timeout_ms` / `CheckSpec.timeout_ms`, reporting `timed_out: true`.
  - Honour `AwaitHumanDirective.expires_at_ms` (`driver.rs:1108`, Row 27: `0` = explicit no deadline; non-zero = countdown + expiry poll) and `poll_interval_ms`; delete the 250 ms polling loop in `drive_cloud` (`engine.rs:7199`, Row 45).
- **Concurrency delegation (`crates/tamma-workflows/src/intake.rs` — Row 38):**
  - Remove local `2 per project / 4 total` and oldest-first limits in Full mode; forward queued issues to Brain via `/v1/triggers/fire(issue_queued)`, narrate `TriggerDecision::Queued` / `Deferred`, and claim promoted `PendingTriggerKind::QueuedWork` items returned by `/v1/triggers/pending` via `POST /v1/triggers/fire(queued_work_ready)`.
- **Remove local autonomy dial checks in Full mode (`brain_exec.rs:176`, `orc.rs:2387` — Rows 15–16):**
  - Report `autonomy_dial` (explicitly validated `0..=100`, rejecting `101..=255`, never clamping) in `ClientStartFacts` (and `StepReceipt.autonomy_dial` when changed mid-run) with **zero local dial check and no local floor** on Brain steps or Full-mode Orchestrator tool calls. Keep only hard execution-safety limits (sandbox confinement, pin integrity, secret-push refusal) reported as structured refusal receipts.
- **Capability gate activation & 3-repo E2E harness:**
  - Flip Desktop's `capabilities::FULL_V3` flag on for Full mode once the 3-repo E2E test passes.
  - **Deploy order:** the gateway (and Elsa) must serve v3 in production before Desktop's rollout gate (`TAMMA_BRAIN_FULL_V3` / `BrainConfig.full_v3`, added in D14-1) is flipped on. Desktop does not fall back to v2 when a v3 start is refused (HTTP 400): the start just fails, so a gate flipped early breaks every Full-mode run.

## Architectural Context

Follow [Architecture §3 Group 5](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#group-5-retries-timeouts-polling--concurrency-rows-2431-38-45), [§6 Rollout & 3-Repo Integration Test](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#6-cross-repo-rollout-capability-gate--3-repo-integration-test), and [§7 Owner Decisions](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#7-owner-decisions-lawh).

## Acceptance Criteria

1. **D14-7.AC1 · Zero Desktop auto-restart; transport vs. workflow retry separated (Rows 24, 26, 29).** A `Halt`, `Failed`, or `BRAIN.UNKNOWN_INSTANCE` response starts **0** new Brain runs from Desktop and surfaces the verbatim code in chat. Unreachable-Brain HTTP `503`/`429` responses retry at the transport layer honouring `retry_after_ms` with the same `client_request_id`.
2. **D14-7.AC2 · Brain controls retries, resumes, timeouts, wait expiry, and polling (Rows 27, 28, 30, 31, 45).** Setting `timeout_ms: 500` times out a `VerifyGate` check and reports `timed_out: true`; `max_retries: 2` retries twice and reports `attempts_used: 3`; `expires_at_ms == 0` stays open indefinitely while a timed wait closes on expiry; zero 250 ms wrapper polling loop exists in Full mode.
3. **D14-7.AC3 · Brain owns issue concurrency, ordering & queued-work dispatch (Row 38).** Submitting 5 issues in Full mode forwards all 5 to Brain without Desktop dropping or reordering them locally; `TriggerDecision::Queued` is narrated cleanly; when an active run finishes, Brain promotes the next queued item onto `/v1/triggers/pending` (`PendingTriggerKind::QueuedWork`) and Desktop claims and starts it idempotently via `/v1/triggers/fire(queued_work_ready)`.
4. **D14-7.AC4 · Brain decides ask-or-run per step with zero local dial check & strict `0..=100` validation (Rows 15–16).** Desktop reports `autonomy_dial` in `ClientStartFacts` (and `StepReceipt.autonomy_dial` on mid-run change) with explicit `0..=100` range validation across Desktop, Gateway, and Elsa (rejecting `101..=255`, never clamping) and performs zero local dial check or local floor enforcement in Full mode; Brain emits `AwaitHuman` whenever confirmation is needed for the reported dial and `StepApprovalMode::Auto` otherwise, while Desktop still enforces hard execution safety (confinement, pin integrity, secret-push refusal).
5. **D14-7.AC5 · Real 3-repo integration test passes before enabling `full_v3`.** Desktop `RemoteRunDriver` + `tamma-brain-server` + `Tamma.ElsaServer` Desktop cell pass: routed start (`auto` → resolved `workflow_id`, v5 token) → receipt → identical replay (cached 200) → conflicting receipt (409 `Conflict`) → `AwaitHuman` wait → stale cursor (`StaleStep`) → mid-run `/v1/workflows/intervene` → completion, and all 11 spec ACs (`AC-1`–`AC-11`) pass with Lite and Local suites green.

## Tests

- **Mandatory 3-repo integration test (live stack):**
  - Spin up `Tamma.ElsaServer` (Desktop cell mode, `EnableFullV3 = true`) + `tamma-brain-server` gateway + Desktop `RemoteRunDriver`:
    1. Start with `workflow_id: "auto"`, `protocol_version: "v3"`, `capabilities: ["full_v3", ...]` → assert resolved `workflow_id: "desktop-work"` sealed in a v5 `run_token` (`FLAG_EXT_PROTOCOL_V3`) and stored in Desktop `BrainStore`.
    2. Submit valid step-1 receipt → advance to step 2 / `AwaitHuman`.
    3. **Identical replay (`routes.rs:664-676`):** Re-submit the exact same step-1 request (`same run_token, same step_seq, identical body`) → assert cached HTTP 200 with `X-Tamma-Idempotent-Replay: true` and no duplicate Elsa transition.
    4. **Conflicting receipt (`routes.rs:677-682`, `api_flow.rs:149-181`):** Re-submit step 1 (`same step_seq`) with a modified receipt body → assert HTTP 409 `Conflict`.
    5. **Stale cursor (`routes.rs:685-690`):** After advancing the run's high-water mark (e.g., to `step_seq >= 2` or past a wait/respond), submit an **uncached** `step_seq` below `high_water` (e.g., `step_seq = 0`, yielding `IdemOutcome::Miss`) → assert it reaches `high_water >= req.step_seq`, returns `StaleStep`, and leaves Elsa state unchanged.
    6. Answer wait via `/v1/workflows/respond` (asserting v5 `FLAG_EXT_PROTOCOL_V3` preserved, `FLAG_EXT_WAIT_ANSWER_STAYS_LOCAL` enforced, and `NextStepResponse.remaining_stages` populated on decline/skip), then call `/v1/workflows/intervene` (`SkipStep`) → assert adapted directive, `remaining_stages`, and `FLOW.INTERRUPTION.RECORDED`.
    7. Submit final `DoneFacts` receipt → assert `Decision::Complete` ends the run cleanly with full `projection.ts` chat narration envelope.
- **Elsa tests:** `BrainCellConcurrencyTests` (`Queued`/`Deferred` + `desktop_queued_work` promotion into `desktop_pending_triggers` / `/v1/triggers/pending` `QueuedWork` + idempotent claim when an active run completes), `BrainCellStepBudgetTests` (timeout/interrupted/retry receipts), `BrainCellWaitExpiryTests`, and `BrainCellAskOrRunTests` verifying ask-or-run changes cleanly when `autonomy_dial` (`0..=100`) is reported at start or updated mid-run and that `autonomy_dial` values `101` and `255` are rejected with HTTP 400 (never clamped).
- **Desktop tests:** `driver.rs` transport-only retry (`503`/`429`/`retry_after_ms`), `max_retries`, `timeout_ms`, `expires_at_ms`, `poll_interval_ms`; `engine.rs` / `brain_exec.rs` asserting 0 auto-restarts on `UNKNOWN_INSTANCE`/`Halt`/`Failed`, 0 local dial checks on Full-mode Brain steps / Orchestrator tool calls (while execution-safety refusals still hold), and rejection (never clamping) of `autonomy_dial > 100`; `intake.rs` concurrency delegation.

## Dependencies

- [D14-5](../story-D14-5/D14-5-brain-driven-new-project-flow-and-triggers.md)
- [D14-6](../story-D14-6/D14-6-typed-step-execution-checks-and-delivery-facts.md)
