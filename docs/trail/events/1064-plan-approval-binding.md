---
schema: 1
kind: pr
pr: 1064
title: Show untruncated redacted plans on human waits and bind approvals by SHA-256
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Added local-only plan-showing evidence and SHA-256 plan-hash approval binding across `tamma-workflows`, `tamma-brain-client`, and `tammad`:
- `KeptStep` now persists the exact lowercase 64-hex `sha256` of the untruncated step output (with `effective_sha256()` fallback and `is_truncated()` covering both `truncated: true` and legacy `CUT_MARKER` rows), and `Workflows` exposes run-scoped `cloud_step_output_by_stage` and `latest_cloud_step_for_wait` lookups that fail closed on missing explicit `evidence_stage_id` or `binds` keys.
- `AwaitHumanDirective` accepts optional `binds` and `evidence_stage_id`, and `StepReceipt` adds `hashes` (max 4 entries, valid wire keys and lowercase 64-hex digests enforced at serialization time; stripped by `desktop-triage` sanitizers).
- `PendingHuman` carries local-only `binds`, `plan_stage_id`, untruncated secret-redacted `plan_body` (omitted from `Debug` and never sent to Brain), `plan_sha256`, and `plan_truncated`. `RemoteRunDriver::await_human` rejects malformed `binds`/`evidence_stage_id` keys and passes an `ApprovedWaitBinding` to `ExactCallExecutor::on_wait_approved` only when `AnsweredBy::User` explicitly chooses `"approve"` on `ActionApproval | PlanDecision`.
- `DaemonExecutor` attaches full local plan evidence via `wait_plan_evidence`, fails closed in `on_wait_approved` whenever a shown plan was truncated or an explicit `binds` stage is missing, and verifies in `tracker_action` that any hash-bound single-use grant still matches the current untruncated local step output before bypassing a second approval prompt (re-asking whenever the plan changed).

## What we learned
- `DaemonExecutor::execute` opens a real blocking governance gate (`TASK.GATE.OPENED`) when a `WorkflowRow` is attached and the governance dial is 0; testing hash-mismatch re-asking through `shell_approvals::watching_gates` proves both that unchanged bound plans skip a second gate and that mutated/truncated/missing bound plans genuinely open a fresh approval card.
- Legacy `KeptStep` rows written before `truncated: bool` was added can still carry `CUT_MARKER`, so checking `KeptStep::is_truncated()` (both the boolean flag and suffix) avoids trusting a truncated legacy plan for hash binding.

## Keep doing
- Enforce closed wire formats (like 64-hex `StepReceipt.hashes`) in custom serializers, not only in tests, so free text can never cross the wire.
- Construct synthetic credential tokens at runtime in redaction tests rather than putting literal token prefixes in committed source files.
