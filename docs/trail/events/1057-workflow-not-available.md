---
schema: 1
kind: pr
pr: 1057
title: Handle WORKFLOW.NOT_AVAILABLE with plain copy, no auto-retry, and no fallback
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Added end-to-end handling for the Brain gateway's `409 WORKFLOW.NOT_AVAILABLE` refusal code across client, daemon, workflow drivers, parent work runs, Orchestrator, CLI, and Desktop UI:
- Added `ErrorCode::WorkflowNotAvailable` (`"WORKFLOW.NOT_AVAILABLE"`) in `tamma-brain-client` (`protocol.rs`, `error.rs`, `protocol_contract.rs`), non-transient so held-back flows fail once on start without retrying or falling back.
- Mapped `ErrorCode::WorkflowNotAvailable` to `"This flow is not available yet."` without echoing server text in `tammad` (`brain_exec.rs`, `ipc/brain.rs`, and `brain_requirements.rs::remote_error`, which serves requirements, debug, and coding runs).
- Halted held `requirements` and `devruns` (debug/coding) runs immediately on `WORKFLOW.NOT_AVAILABLE` without falling back to `local` or leaving them `active` for background `requirements_resume` / `devruns_resume` to retry; closed the crash gap in `requirements_settle_pairs` and excluded `workflow_not_available` from cloud child completion proofs in `devrun_run_child`.
- Updated `engine.rs::implement_via_devrun` so a `halted` + `workflow_not_available` devrun fails the parent work run immediately with `WORKFLOW.NOT_AVAILABLE` instead of triggering automatic devrun continuations (`/c1`, `/c2`).
- Updated `engine.rs::resume_failed` and `drive_step` so an explicit person-initiated Continue resets a `halted` + `workflow_not_available` requirements run (clearing `bookmark_token` and `remote_run_id` too) or clears a halted `devrun` / `devrun_r{n}` pointer and increments `{key}_attempts` so a fresh devrun can start once the flow is released, while background resumes still never retry it. Also scoped `parent_will_stop` note suppression in `devruns/driver.rs` to top-level non-`child/` devruns.
- Handled `WORKFLOW.NOT_AVAILABLE` in `orc.rs::run_failed` via `stop(...)` so the thread shows one `"This flow is not available yet."` note and wakes the Orchestrator `must_ask` with explicit instructions not to resume or start another run.
- Marked `WORKFLOW.NOT_AVAILABLE` as `retryable: false` in `tamma-cli/src/exit.rs` (409 maps to `Exit::Conflict`).
- Mapped `"WORKFLOW.NOT_AVAILABLE"` to `"notAvailable"` guidance in Desktop UI (`tamma-ai.ts`, `catalog.en.ts`, `catalog.ar.ts`, `wave14c.test.ts`) and pinned verbatim code surfacing in `daemon_ops.rs`.

## What we learned
- `tamma-brain-client` errors reach `tamma-workflows` through two separate mappers (`brain_exec::workflow_error` and `brain_requirements::remote_error`).
- Halting a child driver alone is not enough when a parent work run supervises it: `engine.rs::implement_via_devrun` treats any non-`stopped` `halted` devrun as a crash and spawns up to `MAX_AUTO_DEVRUN_CONTINUATIONS` automatic continuations, and `engine.rs::resume_failed` + `drive_step` must handle explicit Continue on a halted requirements run so Continue does not silently stall once the flow is released.
- `requirements_apply` normally converts remote `ReqDecision::Halt` into a fallback to `engine = "local"`, so `workflow_not_available` must explicitly stay halted on `"brain"` rather than falling back to local execution.
- `orc.rs::run_failed` falls through to `run_failed_wake` for unrecognized error codes; terminal "don't retry" codes need an explicit `stop(...)` branch.

## Keep doing
- Whenever adding a terminal non-retryable Brain error code, check all six layers: `tamma-brain-client`, `brain_exec::workflow_error` AND `brain_requirements::remote_error`, the `requirements`/`devruns` drivers (no background retry, no local fallback), the parent work run in `engine.rs` (devrun continuation AND explicit Continue), `orc::run_failed`, and `tamma-cli/src/exit.rs` (`retryable: false`).
