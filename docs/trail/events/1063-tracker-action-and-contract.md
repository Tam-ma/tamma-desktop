---
schema: 1
kind: pr
pr: 1063
title: Add tracker_action, full ExactCall contract pass-through, and pinned brain-protocol-contract.v1 CI suite
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
- Extended `crates/tamma-brain-client/src/protocol.rs` to cover the full `tamma-brain` v1 contract (`brain-protocol-contract.v1.json` pinned at `Tam-ma/tamma-brain@4f8dbabe925977b7b9c1852cbe7d1adbb9413050`):
  - All 9 `ExactCall` variants (`provider_turn` with optional `timeout_ms`, `verify_gate` with `checks`, `git_action` with `base_ref`/`allow_detached`, `mcp_tool`, `file_issue`, `project_probe`, `hygiene_action`, `done_facts`, and `tracker_action` with wire shape `{"type":"tracker_action","action":"<key>"}` plus optional `params` for forward compatibility with engine 9+).
  - Optional `StepDirective` fields (`step_kind`, `narration`, `timeout_ms`, `poll_interval_ms`, `retry_policy`, `approval_policy`), `StepReceipt.acceptance` (`AcceptanceCounts`) & `StepReceipt.result` (closed `^[a-z][a-z0-9_-]{0,31}$`), `ChildRunSummary.summary_id`, `SpawnSubWorkflows.child_states`, `SubWorkflowSpawn.inputs`/`reads_stages`, and `ErrorCode::CellUnknownCallType` (`CELL.UNKNOWN_CALL_TYPE`).
- Wired `ExactCall::TrackerAction` in `crates/tammad/src/brain_exec.rs` and `crates/tamma-brain-client/src/driver.rs`:
  - Resolves every `tracker_action` key against the shipped action matrix: unknown keys return `Blocked` (`tracker_action.unknown_action`), denied keys return `Blocked` (`tracker_action.denied`) with `ActionOutcome::Denied` (never `needs_approval`), and known keys Desktop cannot execute yet return `Blocked` (`tracker_action.unsupported`, never `Succeeded`).
  - `PendingHuman::from_directive` preserves matrix action keys (`is_wire_id`), and `ExactCallExecutor::on_action_approved` records a single-use approval per `(run_id, canonical_matrix_id)` when `HumanWaitKind::ActionApproval` is answered `"approve"` by `AnsweredBy::User`; the grant is consumed once only when `params.is_none()` so changed targets/params always re-ask.
  - Added plain-English formatting for `failed_and_undone` ("It failed and was undone.") and `undo_failed` ("It failed, and the undo failed too.") in `format_escalation_message`.
- Added pinned contract fixture `crates/tamma-brain-client/tests/fixtures/brain-protocol-contract.v1.json` (+ `.sha`) and `crates/tamma-brain-client/tests/protocol_contract.rs` verifying exact round-trips of every call type, directive, receipt, escalation, and unknown-call error while tolerating additive top-level keys (`active_runs`, `lite`, future keys).

## What we learned
- Running the pinned contract test immediately caught that `StepReceipt` was missing `acceptance` (`AcceptanceCounts`), while confirming Desktop's outbound serializer intentionally strips unallowlisted free-text `notes` and `documents[].summary` and omits empty `documents: []`.
- `PendingHuman::from_directive` previously filtered `action_key` strictly to the three delivery actions, which would have dropped matrix action keys from `action_approval` waits; expanding it to `is_delivery_action(k) || is_wire_id(k)` preserves dotted/colon matrix IDs while still rejecting arbitrary paths or free text.
- `StepReceipt.action_key` stays restricted to delivery action keys (`omit_action_key`), so `driver.rs` carries `ActionOutcome::Denied` / `Done` from `TrackerAction` separately without leaking non-delivery keys or ever emitting `needs_approval`.

## Keep doing
- Pin `schemas/contract/brain-protocol-contract.v1.json` by commit SHA from `Tam-ma/tamma-brain` and tolerate unknown top-level fixture keys so additive contract bumps never break Desktop CI.
- Keep unimplemented matrix-backed `tracker_action` calls failing closed (`tracker_action.unsupported`) rather than reporting `Succeeded`.

## Open
- Once `#1056` (`reads_stages`) and `#1060` (`WorkflowCatalogResponse` / `StartRunResponse.delivers_changes`) land on `main`, enable their contract assertions in `protocol_contract.rs` when syncing this branch with `origin/main`.
