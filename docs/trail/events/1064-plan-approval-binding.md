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
Added local-only plan-showing evidence and SHA-256 plan-hash approval binding across `tamma-workflows`, `tamma-brain-client`, `tammad`, and the Desktop wait card:
- `KeptStep` now persists the exact lowercase 64-hex `sha256` of the untruncated step output, with `is_truncated()` (covering both `truncated: true` and legacy `CUT_MARKER` rows) and `verified_untruncated_sha256()` (recomputing SHA-256 from live untruncated text and failing closed on mismatch or truncation). `Workflows` exposes run-scoped `cloud_step_output_by_stage` and `latest_cloud_step_for_wait` lookups that fail closed on missing explicit `evidence_stage_id` or `binds` keys, plus `authorize_cloud_action_forced` to force an explicit human approval card even at high governance dials.
- `AwaitHumanDirective` accepts optional `binds` and `evidence_stage_id`, and `StepReceipt` adds `hashes` (max 4 entries, valid wire keys and lowercase 64-hex digests enforced at serialization time; stripped by `desktop-triage` sanitizers).
- `PendingHuman` carries local-only `binds`, `plan_stage_id`, untruncated secret-redacted `plan_body` (omitted from `Debug` and never sent to Brain), `plan_sha256`, and `plan_truncated`. `normalizeBrainWaits` preserves these fields without slicing `plan_body`, and `BrainWaitCard.svelte` renders the full untruncated plan body (plus a truncation warning when `plan_truncated` is set).
- `RemoteRunDriver::await_human` rejects malformed `binds`/`evidence_stage_id` keys and passes an `ApprovedWaitBinding` (preserving explicit `evidence_stage_id` as well as `binds`) to `ExactCallExecutor::on_wait_approved` only when `AnsweredBy::User` explicitly chooses `"approve"` on `ActionApproval | PlanDecision`.
- `DaemonExecutor` attaches verified local plan evidence via `wait_plan_evidence` (marking live digest mismatches as `invalid: true` -> `plan_invalid` rather than absent evidence), fails closed in `on_wait_approved` whenever a shown plan was truncated, invalid, or an explicit `binds`/`evidence_stage_id` could not be satisfied (recording `RequireHuman` rather than an unbound grant), and re-verifies the live untruncated step output hash in `tracker_action` before honoring a single-use grant (forcing a fresh human approval card via `authorize_cloud_action_forced` even at dial 100 — including for parameterized calls — whenever a bound plan changed or `RequireHuman` was recorded).

## What we learned
- `normalizeBrainWaits` in `apps/desktop/src/lib/brain/tamma-ai.ts` is an explicit field allowlist, so adding fields to `PendingHuman` in Rust is invisible to the Desktop UI until `normalizeBrainWaits` and `BrainWaitCard.svelte` also carry and render them.
- Falling through to ordinary `authorize_cloud_action` (`force_human = false`) on a plan-hash mismatch is not sufficient at high governance dials (e.g. dial 100), where ordinary governance auto-approves; a forced-human path (`authorize_cloud_action_forced`) is required to guarantee renewed human approval.
- Live hash binding must recompute SHA-256 from untruncated live text (`verified_untruncated_sha256`) rather than trusting a persisted digest field alone.

## Keep doing
- Enforce closed wire formats (like 64-hex `StepReceipt.hashes`) in custom serializers, not only in tests, so free text can never cross the wire.
- Construct synthetic credential tokens at runtime in redaction tests rather than putting literal token prefixes in committed source files.
