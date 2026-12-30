---
schema: 1
kind: pr
pr: 1384
title: "blocks.v1 piece 1 PR 9d: route-derived yes, late-no borders, real card actions, and rich card display"
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Hardened `blocks.v1` piece-1 card classification, late-No borders, app-card button effects, and Desktop card rendering while keeping `SUPPORTED_BLOCKS_V1_PIECE = 0`:
- Added `BlockDriver::classify_ask_buttons` to derive `is_yes`, app words (`Yes`, `No`, `Goes on`, `Work on it again`, `End the run`, `No, end the run`, `No, work on it again`), and cleaned button labels strictly from the stage route graph, and to filter unshowable cards down to `no`, `Work on it again`, and `End the run`.
- Changed `compute_live_work_from_store_and_disk` and `compute_reads_snapshot` so steps in `reads` that have not produced output yet are hashed as `not_made` and displayed as `"not made"` without marking the card unshowable; saving a first version later voids any pending `yes`.
- Updated `blocks_v1.late_no` to read run state, `begun`, and the true last answered flow card inside the per-run lock and `IMMEDIATE` transaction, refusing to skip past a `no` or `handover`.
- Reset `begun = BegunState::NotBegun` atomically on every accepted flow answer in both `blocks_v1.answer` and `BlockDriver::step_once`.
- Split `"Stop it"` on the late-No card so `AiStartWritten` (no report out) reverts to the question with `no` instead of ending the run, while `ReportMayHaveGoneOut` builds a `stopped` report with `state: {}`.
- Fixed `on_report_clearly_refused` to clear `state` to `{}`, and added `ensure_stopped_report_for_open_block` in `init_or_resume_block` so an accepted earlier report with `late_no_stop_pressed` builds the `stopped` report for the next open block.
- Updated `Take the part` and `Go on without it` to preserve existing step text in `blocks_v1_texts` and advance along the partial / `without_it` routes (refusing `Go on without it` when no `without_it` route exists).
- Wired `Try again` (`failed_step`) and `Give a direction` to reset `try_count = 0`, refused `Give a direction` in multi-result or stateful blocks, preserved flow loop counters on `circle_limit` `Go on`, restarted the block at stage 0 with fresh counters and open-point reasons on `Work on it again`, and stopped `apply_pending_card_actions` from consuming host-level actions without executing them.
- Enriched `step_once_interactive` card display payloads (flow question text, unfolded status line, work items, `not_made` steps, open-point reasons, app-worded button labels), routed `by_level` / `orchestrator` asks through the unified driver path, made `step_once_interactive` return an existing matching open card without superseding it, preserved words from any void answer as an open wish, and updated `OrcRow.svelte` to render the enriched display and refresh `blocks_v1_open_card` after every answer.

## What we learned
- Guessing `is_yes` from button names misclassifies both non-standard approval buttons (missing version/open-point checks) and rework buttons named `take`; classifying from the live route graph once in `classify_ask_buttons` keeps cards, levels, and the Orchestrator consistent.
- Checking `begun` or loading the last answered card outside the per-run lock and `IMMEDIATE` transaction allows an AI start or report transmission to race with `blocks_v1.late_no`.

## Keep doing
- Test every card button against concrete persisted state changes (next stage, loop counters, `try_count`, preserved `blocks_v1_texts`, and outbound report JSON), never only `status == "action_applied"`.
