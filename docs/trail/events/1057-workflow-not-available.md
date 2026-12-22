---
schema: 1
kind: pr
pr: 1057
title: Handle WORKFLOW.NOT_AVAILABLE with plain copy, no retry, and no fallback
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Added end-to-end handling for the Brain gateway's `409 WORKFLOW.NOT_AVAILABLE` refusal code across client, daemon, workflow drivers, Orchestrator, CLI, and Desktop UI:
- Added `ErrorCode::WorkflowNotAvailable` (`"WORKFLOW.NOT_AVAILABLE"`) in `tamma-brain-client` (`protocol.rs`, `error.rs`, `protocol_contract.rs`), non-transient so held-back flows fail once on start without retrying or falling back.
- Mapped `ErrorCode::WorkflowNotAvailable` to `"This flow is not available yet."` without echoing server text in `tammad` (`brain_exec.rs`, `ipc/brain.rs`, and `brain_requirements.rs::remote_error`, which serves requirements, debug, and coding runs).
- Halted held `requirements` and `devruns` (debug/coding) runs immediately on `WORKFLOW.NOT_AVAILABLE` without falling back to `local` or leaving them `active` for `requirements_resume` / `devruns_resume` to retry.
- Handled `WORKFLOW.NOT_AVAILABLE` in `orc.rs::run_failed` via `stop(...)` so the thread shows `"This flow is not available yet."` and the Orchestrator is woken `must_ask` with explicit instructions not to resume or start another run.
- Marked `WORKFLOW.NOT_AVAILABLE` as `retryable: false` in `tamma-cli/src/exit.rs` (409 maps to `Exit::Conflict`).
- Mapped `"WORKFLOW.NOT_AVAILABLE"` to `"notAvailable"` guidance in Desktop UI (`tamma-ai.ts`, `catalog.en.ts`, `catalog.ar.ts`, `wave14c.test.ts`) and pinned verbatim code surfacing in `daemon_ops.rs`.

## What we learned
- `tamma-brain-client` errors reach `tamma-workflows` through two separate mappers: `brain_exec::workflow_error` for chat/cycle runs and `brain_requirements::remote_error` for requirements, debug, and coding runs. Leaving `remote_error` untouched would have displayed `"Tamma AI could not take this step. Tamma tries again."` and left those runs `active` to be retried on resume.
- `requirements_apply` normally converts remote `ReqDecision::Halt` into a fallback to `engine = "local"`, so `workflow_not_available` must explicitly stay halted on `"brain"` rather than falling back to local execution.
- `orc.rs::run_failed` falls through to `run_failed_wake` (which instructs the Orchestrator to fix and restart the run) for any unrecognized error code; terminal "don't retry" codes need an explicit `stop(...)` branch.

## Keep doing
- Whenever adding a terminal non-retryable Brain error code, check all five layers: `tamma-brain-client`, `brain_exec::workflow_error` AND `brain_requirements::remote_error`, the `requirements`/`devruns` drivers (no retry, no local fallback), `orc::run_failed`, and `tamma-cli/src/exit.rs` (`retryable: false`).
