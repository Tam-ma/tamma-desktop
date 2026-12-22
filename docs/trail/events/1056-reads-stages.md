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
- Advertised client capability `"reads_stages"` in start request `capabilities` and `x-tamma-client-capabilities` (`optional_max_turns,reads_stages`) so Lite (`Tam-ma/tamma-brain#70`) and Elsa (`Tam-ma/tamma#791`) refuse older clients with HTTP 426 instead of silently dropping declared inputs.
- Stored `truncated: bool` per kept local step output (`MAX_STEPS = 32`, `MAX_TEXT = 64 KiB`), assembled `reads_stages` locally in declared order (reading latest attempt on loops; never sending step text to Brain), recorded `missing_stages` and `truncated_stages` on `WORKFLOW.INPUTS.RECORDED`, stopped mutating steps closed on missing or truncated inputs, and let read-only steps continue with an explicit note.
- Preserved legacy `desktop-issue-cycle` role-based input lookup when `reads_stages` is omitted.

## What we learned
- `TurnPermissions::is_mutating()` on `main` checks `write || bash || run_tests || run_lint`; once `#1055` (matrix-key tool resolution) merges, `is_mutating()` must also reflect matrix keys that mutate the worktree or external state (`matrix_mutates_tree` / non-read-only matrix actions) so a step holding only a mutating matrix key also fails closed on missing or truncated stage outputs.
- Recording `WORKFLOW.INPUTS.RECORDED` before returning `STAGE_OUTPUT_MISSING` or `STAGE_OUTPUT_TRUNCATED` keeps the missing/truncated stage ids visible in the audit log even when a mutating step stops before running a provider turn.

## Keep doing
- Pair protocol additions that change step semantics (`reads_stages`) with an advertised client capability in both start bodies and the header-negotiated start path (`x-tamma-client-capabilities`) so older clients fail loudly with HTTP 426 rather than running half-blind.

## Open
- Once `#1055` lands on `main`, merge `origin/main` into `reads_stages` (or follow up) so `TurnPermissions::is_mutating()` also covers non-read-only matrix action keys.
- Delete the legacy `desktop-issue-cycle` role-based input lookup table in `cloud_inputs.rs` once `desktop-issue-cycle` declares `reads_stages` explicitly.
