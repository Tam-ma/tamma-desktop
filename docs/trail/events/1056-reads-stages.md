---
schema: 1
kind: pr
pr: 1056
title: Explicit reads_stages step-output forwarding and reads_stages client capability
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Added explicit `reads_stages` step-output forwarding across `tamma-brain-client`, `tamma-workflows`, and `tammad`:
- `StepDirective.reads_stages` (`Vec<String>`, max 8, wire-id validated, no duplicates, no self-reference) and closed receipt reasons `inputs.missing`, `inputs.stage_missing`, `inputs.stage_truncated`, `inputs.invalid_reads_stages`.
- Advertised client capability `"reads_stages"` on normal start paths (v2 start body `capabilities` and header-negotiated `x-tamma-client-capabilities`) while keeping it off `desktop-debug`, `desktop-coding`, and `desktop-requirements` starts (which also halt/fail closed if given a non-empty `reads_stages`, including coding children spawned under a `reads_stages`-capable parent).
- Scoped `KeptStep` by `run_id` so continuations and parent/child runs never leak or shadow outputs across Brain runs; pruned superseded attempts before oldest unique stages on `MAX_STEPS` eviction and tracked evicted tombstones so read-only notes distinguish evicted from never-ran outputs.
- Kept `cut(text, MAX_TEXT)` within `MAX_TEXT` bytes including its cut marker so `inputs::fenced` does not slice leading bytes a second time; treated empty outputs and missing-verdict reviews as non-completed; failed the step closed (`step.failed`) if saving a step's local output fails.
- Enforced `reads_stages` up front in `DaemonExecutor::execute` (before approvals, worktree creation, `expect_cloud_plan`, or dispatching `GitAction` / `FileIssue` / `sync` / triage writes), judging `mutating` from the whole directive (`write || shell` for provider turns, any mutating `GitAction`/`FileIssue`/`McpTool`/`sync`/triage write), and noting unavailable stages even on workflow-less read-only executors.
- Recorded `WORKFLOW.INPUTS.RECORDED` with `status: "blocked"` (plus `missing_stages` / `truncated_stages` / `invalid_reads_stages`) when a step stops closed.

## What we learned
- `KeptStep` originally had no `run_id`, which works for legacy `desktop-issue-cycle` continuations but would let a restarted continuation or child run satisfy an explicit `reads_stages` check with stale output from a different Brain run. Scoping explicit `reads_stages` lookup by `run_id` while leaving legacy role lookup intact preserves continuations without weakening `reads_stages`.
- Advertising a capability unconditionally in the start header (`x-tamma-client-capabilities`) leaks it onto specialized run types (`desktop-debug`, `desktop-coding`, `desktop-requirements`) whose start bodies intentionally omit it; mirroring explicit `StartRunRequest.capabilities` into the header keeps body and header consistent.
- `TurnPermissions::is_mutating()` checks `write || shell` (covering `write`/`edit` and all `Bash`-backed tools `bash`, `run_tests`, `run_lint`). Once `#1055` lands on `main`, `is_mutating()` must also cover non-read-only matrix action keys.

## Keep doing
- Pair protocol additions that change step semantics (`reads_stages`) with an advertised client capability only on the run types that actually implement them, and fail closed on specialized run drivers and children if a server sends the field anyway.

## Open
- Once `#1055` lands on `main`, merge `origin/main` into `reads_stages` (or follow up) so `TurnPermissions::is_mutating()` also covers non-read-only matrix action keys.
- Delete the legacy `desktop-issue-cycle` role-based input lookup table in `cloud_inputs.rs` once `desktop-issue-cycle` declares `reads_stages` explicitly.
