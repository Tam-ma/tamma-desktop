# Story D13-7: Brain-Driven Retries, Timeouts, Concurrency & Autonomy Boundary

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 15, 16, 24, 26, 27, 28, 29, 30, 31, 38, 45 · **Est. Effort:** 5–8 days

## User Story

As a **Full-mode user running long or concurrent workflows**,  
I want Brain to control step retries, command timeouts, wait deadlines, polling cadence, and issue concurrency—while my local autonomy dial remains a clear, documented safety boundary and lost runs never spin in an infinite restart loop,  
So that Full-mode execution is predictable, bounded, and completely free of hidden Desktop flow loops.

## Scope

> **Owner Decision Dependencies (#1 Rows 15–16, #3 Row 24):**
> - **Rows 15–16:** Built to recommended Option A—Desktop's local autonomy dial + Action Catalog stays as the **one agreed machine-level safety exception** (tighten-only: can escalate `Auto`/`FollowDial` → `NeedsApproval`/`Denied` and report `ActionOutcome`, never loosen Brain's `AlwaysAsk`/`Insist`). If the owner chooses Option B in Lawh, Desktop removes local dial checks for Brain steps and executes Brain's per-step `approval_policy` directly.
> - **Row 24:** Built to recommended cap—0 auto-restarts on failed/halted runs; at most **1** automatic re-attach/resume attempt on `BRAIN.UNKNOWN_INSTANCE`, then narrate and ask the user.

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- **Per-step retry, timeout, and poll budgets (`DesktopCyclePolicy.cs`, `DesktopDebugPolicy.cs`, `DesktopCodingPolicy.cs`, `DesktopNewProjectPolicy.cs`):**
  - Emit `StepDirective.timeout_ms`, `poll_interval_ms`, and `retry_policy { max_retries, backoff_base_ms, backoff_max_ms, max_turn_resumes }` on every step directive.
  - Emit `AwaitHumanDirective.expires_at_ms` (`0` for explicit no-deadline waits, or real epoch ms for timed waits) and `poll_interval_ms`.
  - Handle `StepReceipt.timed_out`, `interrupted`, and `attempts_used` cleanly in workflow retry/escalation branches.
- **Seat-level concurrency & issue queue ordering (`BrainCellTriggerService.cs` — Row 38):**
  - Enforce per-project and per-seat active-run concurrency limits and issue queue ordering server-side using the Elsa cell's active runs index; return queued/deferred `TriggerDecision` when slots are full and dispatch next queued issue when a run finishes.
- **Step approval policy (`StepDirective.approval_policy` — Rows 15–16):**
  - Annotate every step with `StepApprovalPolicy { mode, action_id, action_level }` so Desktop's Action Catalog check (Option A) or direct execution (Option B) has exact semantics.

### Desktop (`Tam-ma/tamma-desktop`)
- **Honour Brain retries, timeouts, deadlines, and polls (`crates/tamma-brain-client/src/driver.rs`, `crates/tammad/src/brain_exec.rs`, `crates/tamma-workflows/src/engine.rs` — Rows 27, 28, 29, 30, 31, 45):**
  - Read and execute `StepDirective.retry_policy` (falling back to `StepDirective.max_retries`) on transient local step failures and interrupted turns, reporting `attempts_used` and `interrupted` (Rows 28, 31).
  - Replace hardcoded 15-min `CHECK_TIMEOUT` (`brain_exec.rs:95`, Row 30) and 10-min test timeout (`service.rs:86`, Row 31) with `StepDirective.timeout_ms` / `CheckSpec.timeout_ms`, reporting `timed_out: true`.
  - Honour `AwaitHumanDirective.expires_at_ms` in `driver.rs:1108` (`0` = no deadline; non-zero = countdown timer + expiry event poll, Row 27).
  - Honour `poll_interval_ms` on waits and remove the 250 ms polling loop in `drive_cloud` (`engine.rs:7199`, Row 45). Keep bounded HTTP transport retry in `driver.rs:322` only for unreachable-Brain network/503/429 errors, honouring `ApiErrorBody.retry_after_ms` (Row 29).
- **Bounded recovery & verbatim error codes (`engine.rs:7206`, `brain_exec.rs:2164` — Rows 24, 26):**
  - Delete Desktop's uncapped auto-restart loop (`engine.rs:7206-7253`) and synthetic `"expired"` status remapping (`brain_exec.rs:2164-2203`).
  - Surface Brain's `ErrorCode` (`UnknownInstance`, `RunTokenExpired`) and `HaltCode` verbatim; apply strictly the owner-approved Row 24 cap (max 1 automatic recovery attempt on `UNKNOWN_INSTANCE`, 0 on failed/halted, then narrate & ask user).
- **Concurrency delegation (`crates/tamma-workflows/src/intake.rs` — Row 38):**
  - Remove local `2 per project / 4 total` and oldest-first limits in Full mode; report queued issues and active counts to Brain via `/v1/triggers/fire(issue_queued)`.
- **Autonomy dial contract (`brain_exec.rs:176`, `orc.rs:2387` — Rows 15–16):**
  - Enforce tighten-only invariant (Option A): Desktop's local dial can escalate `Auto`/`FollowDial` → `NeedsApproval`/`Denied` (reporting `ActionOutcome`), can **never** downgrade Brain's `AlwaysAsk`/`Insist`, and is documented as the single agreed local safety boundary. (Or remove local dial checks per Option B if owner chooses it.)
- **Full-mode zero-hardcoded regression guard:**
  - Add an automated audit/integration test suite covering all 49 rows' invariants to prevent new hardcoded flow logic from re-entering Desktop Full mode.

## Architectural Context

Follow [Architecture §3 Group 5](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#group-5-retries-timeouts-polling--concurrency-rows-2431-38-45) and [§7 Open Owner Decisions](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#7-open-owner-decisions-for-lawh-approval-before-code).

## Acceptance Criteria

1. **D13-7.AC1 · `max_retries`, `timeout_ms`, and `max_turn_resumes` come from Brain (Rows 28, 30, 31).** Setting `timeout_ms: 500` on a mock Brain `VerifyGate` times out the local command at ~500 ms and sends `timed_out: true`; setting `max_retries: 2` retries twice and reports `attempts_used: 3`.
2. **D13-7.AC2 · `expires_at_ms` and `poll_interval_ms` honoured (Rows 27, 29, 45).** A wait with `expires_at_ms == 0` stays open indefinitely; a wait with a past/expiring `expires_at_ms` closes cleanly and polls Brain for `run.human_wait_expired`; zero 250 ms polling loop exists in Full mode.
3. **D13-7.AC3 · No uncapped auto-restart (Rows 24, 26).** A `Halt` or `Failed` Brain run triggers 0 automatic restarts. `BRAIN.UNKNOWN_INSTANCE` triggers at most the owner-approved cap (default: 1), then narrates the error and asks the user.
4. **D13-7.AC4 · Brain owns issue concurrency & ordering (Row 38).** In Full mode, Desktop does not drop or reorder a 3rd project issue or 5th global issue locally; Brain controls queue admission and ordering.
5. **D13-7.AC5 · Autonomy dial tighten-only property (Rows 15–16).** Property test proves Desktop's local dial can never loosen Brain's `AlwaysAsk` or `Insist` directive, while accurately reporting `ActionOutcome::{Done, NeedsApproval, Denied}` back to Brain.
6. **D13-7.AC6 · End-to-end Full-mode acceptance suite passes.** All 10 product spec acceptance criteria (`AC-1`..`AC-10`) pass in automated Desktop + mock-Brain + Elsa integration tests, with Lite and Local-only test suites green.

## Tests

- **Elsa tests:** `BrainCellConcurrencyTests` (per-project/per-seat caps & queue dispatch), `BrainCellStepBudgetTests` (timeout/interrupted/retry receipts), and `BrainCellWaitExpiryTests` (`expires_at_ms == 0` vs timed expiry).
- **Desktop tests:**
  - `driver.rs` unit tests for `max_retries`, `timeout_ms`, `expires_at_ms` (0 vs expired), `poll_interval_ms`, and HTTP `retry_after_ms`.
  - `engine.rs` / `brain_exec.rs` regression test asserting `UNKNOWN_INSTANCE` stops after the Row 24 cap and `Halt`/`Failed` performs 0 restarts.
  - Property test for Row 15–16 tighten-only dial contract.
  - `intake.rs` Full-mode concurrency delegation test (submitting 5 issues forwards all to Brain).

## Dependencies

- [D13-5](../story-D13-5/D13-5-brain-driven-new-project-flow-and-triggers.md)
- [D13-6](../story-D13-6/D13-6-typed-step-execution-checks-and-delivery-facts.md)
- **Owner Decisions:** #1 (Rows 15–16 local autonomy dial exception) and #3 (Row 24 auto-restart cap).
