---
schema: 1
kind: pr
pr: 862
title: Record the real owner role on every role-bearing event
date: 2026-12-18
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

In a benchmark run on roombook, Brain's `desktop-coding` flow routed its `design` stage from `planner` to `architect` and ran on `architect`'s model list, yet the events recorded `role: "developer"`, `workRole: "architect"` and `routingRole: "planner"` on `PROVIDER_RUN.ROLE.RESOLVED`, and `role: "planner"` on `ACT.SESSION.STARTED` and `WORKFLOW.INPUTS.RECORDED`. A single `recorded_role` in `tamma-providers::roles` now gives every role-bearing event the owner role whose model list actually picked the model (`chat`, `developer`, `tester`, `architect`, `reviewer`, `writer`, `ux_designer`, `lead`). Brain's raw step role survives only as `brainRole`, stage labels such as `design` go in `stage`, the conflicting `workRole` and `routingRole` fields are no longer emitted, and the `TurnPlace::step_role` override that wrote `developer` for `design` is gone. Readers in `tammad`, `tamma-cli` and Desktop keep fallbacks for legacy stored events. A new end-to-end test, `tammad/tests/brain_role_records.rs`, runs the `tamma-ai.issue-to-pr` flow and checks every role-bearing event and the timing turns. 19 commits, about 14,000 lines added across crates and Desktop; the frontend suite passed 2,925/2,925 tests.

## What we learned

The PR grew from role recording into model and cost attribution, through about ten review rounds:
- Never guess the model. When the provider-reported model is missing or ambiguous, record `unknown`, keep the launched and requested models separate from the reported one, and price from a separate key that is always marked Estimated. The Claude token-count fallback and ambiguous alias matching were removed.
- Record a per-model token breakdown from each harness and price each model's own tokens. Compute one authoritative turn cost and flag `split_mismatch` when the per-model entries disagree with a provider-reported total, rather than re-summing or inventing shares. A cost-allocation scheme (`CostSource::Allocated`) was added and then removed as too clever: an untied turn-level total stays its own `unknown` entry and renders as "unknown" or "at least $X, some unknown", not `$0.00`.
- A provider-reported cost may be cumulative for the session (Claude `total_cost_usd`) or incremental (assistant `costUSD`). Carry that distinction on the outcome and subtract a watermark only for cumulative totals.
- Failures cost money too. `ProviderError::partial_outcome` (skipped in serialization) carries accumulated usage, cost and model out of every driver's error path, and failed turns go through the same pricing, ledger and finish-event path as successful ones.
- Join `ACT.SESSION` and `WORKFLOW.INPUTS` events in `run_timing` by `live_turn_id`, with a legacy turn id fallback, so retries and fast turns never consume a later step's inputs.
- The thread database moved to schema v6 with `requested_model` split from the reported model, and the migration is an act site that must be listed. Legacy `model_id` values are migrated into `requested_model`.
- The change also carried Windows CI work: a Condvar wait in `GitCmd::run_allow_fail` replaced 25 ms and 5 ms sleep polls, one template git repository per test binary replaced seven git processes per workflow setup, the two large `verified_done` tests were split without dropping cases, and a favicon-fixture server now synchronizes with `/__wait_path`. A redesign of settle handling was started and then reverted to keep this PR focused, so it is deferred to a follow-up PR.
