---
schema: 1
kind: pr
pr: 1376
title: Make blocks.v1 driver step writes atomic and persist points-card exit state
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Made every `BlockDriver::step_once` transition commit atomically in ONE SQLite `IMMEDIATE` transaction (`run_ai_task_step_with_tx_hook`, `run_ask_step_with_tx_hook`, `append_record_note_in_tx`, `save_driver_state_in_tx`), saving step result/answer/record note together with `last_chosen_option`, loop counters, state, and the real computed `next_step`. Persisted `pending_end_result` in `blocks_v1_driver_state` when a block finishes into `NeedsPointsCard` so resuming after the points card goes straight to the same block report without restarting from stage 0. Added crash-at-every-write tests across all step kinds, a planted `split_driver_state_write` fault test, a points-card resume test, and cleared three test-assertion CodeQL alerts. `SUPPORTED_BLOCKS_V1_PIECE` remains `0`.

## What we learned
- Computing the pure route transition (`compute_transition`) before opening the transaction lets `task`, `ask`, and `record` persist both domain output and next-step cursor inside the same `IMMEDIATE` transaction and pass the real `next_step` to `blocks_v1_answers`.
- Keeping `pending_end_result` in `blocks_v1_driver_state` ensures `init_or_resume_block` never treats an empty frame stack waiting on the points card as an uninitialized block.
