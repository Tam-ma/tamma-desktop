---
schema: 1
kind: pr
pr: 1385
title: "blocks.v1 piece 1 PR 10b: checked send loop, multi-block late-no hardening, and 22-file playback"
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Completed PR 10b for `blocks.v1` piece 1 while keeping `SUPPORTED_BLOCKS_V1_PIECE = 0`:
- Added `BlocksV1Client::{start_run_checked, send_report_checked, where_is_run_checked}` in `crates/tamma-brain-client/src/blocks_v1.rs` so every 200 answer passes through `raw_server_fingerprint`, `parse_blocks_v1_200_answer`, `check_server_answer_against_local_record`, and `update_exhausted_outer_counters`, and `409 not_this_step` / `409 already_answered` automatically queries `POST /v1/runs/where`.
- Added exact `if` branch evaluation (`is` exact JSON equality without `1 == true`, numeric `at_least`, unknown value follows both branches) and `update_exhausted_outer_counters` (clears any counter reset on any possible way of the reported result before syncing the new block's outer counters to `at_limit`).
- Hardened multi-block late-No and card classification: persisted `block_number` on `blocks_v1_open_cards` and `report_may_be_out_block` / `report_had_uncertain_send` on `blocks_v1_run_state`, prevented `pre_start` from overwriting `ReportMayHaveGoneOut`, preserved `late_no_hold` across report accept/refusal until the open late-No card is answered, reset `begun` on clear refusal only when no uncertain send occurred, recorded `settled_at` on `blocks_v1_open_points` so points settled by app cards after an answer reopen on late-No, shared `tracked_files` across Person/Level/Orchestrator via `step_once_with_files`, added `changed_files` and step titles to card display, failed closed on unknown step kinds and unresolvable routes, compared whole canonical read names, unified `tool_may_change_files`, checked for an existing open card before asking Level/Orchestrator, read `handover` from the stage's `"handover"` field (`SavedCardButton::is_handover`), required recorded `partial_option` on `TakePart`, and required single-result stateless `block_json` on `WorkOnItAgain`.
- Added `crates/tamma-workflows/tests/blocks_v1_piece1_pr10b_playback.rs` with per-case accounting across all 22 app-side `messages/*.json` files, an in-memory mutation-sensitivity test across all 19 piece-1 files, and a two-block store-reopen integration test.

## What we learned
- Tracking `report_may_be_out` per block number (and refusing to let a later block's AI start overwrite `ReportMayHaveGoneOut`) is essential so a late-No after block 1 closes can never restore block 1's state while the server is already on block 2.
- Reading `handover` from the stage field (`is_handover`) rather than comparing against the literal option name `"handover"` avoids both breaking non-default handover option names and misclassifying a flow option literally named `"handover"`.
