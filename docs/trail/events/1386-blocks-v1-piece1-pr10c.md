---
schema: 1
kind: pr
pr: 1386
title: "blocks.v1 piece 1 PR 10c: 5-file case playback and partial/refusal/file/handover fixes"
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Implemented `blocks.v1` piece-1 PR 10c (`SUPPORTED_BLOCKS_V1_PIECE` stays `0`):
- `AiStepReply::OnlyAPart` now stays at the current step with `last_partial_option` saved, retries once automatically (`StepPartialRetryOrCard` -> `StepRetryScheduled`), and then surfaces `NeedsFailedStepCard` so only `"Take the part"` advances along the partial route from that step.
- `one_move::on_report_clearly_refused` keeps `pending_report` beside `late_no_hold` (so `"Let it finish"` resends the exact report across restarts) and rewrites an open same-block `late_no` card in the same transaction so its copy and `"Stop it"` button reflect that the server refused the report.
- `compute_live_work_from_store_and_disk` and `build_changed_files_display` represent deleted (`NotFound`) and binary (non-UTF-8) tracked files as distinct digest/display states while still failing closed on unreadable I/O errors; `BlocksV1Card.svelte` and `OrcRow.svelte` render `changed_files`.
- `BlockDriver` enforces that an Orchestrator ask stage with an open point only allows a choice that goes back (`Work on it again`, no words) and otherwise takes the stage's `handover` route to the person's own question.
- Replaced the superseded word-substring playback harness with `blocks_v1_piece1_pr10c_playback.rs`, playing a verified subset of cases across `one-move`, `open-points`, `step-broke-off`, `yes-to-what-was-shown`, and `after-a-restart` with 1-to-1 outcome assertions, honest `NotPlayed` accounting for remaining scenes, and swap-expect + rule-removal mutation proofs.

## What we learned
- Substring-list playback creates false positives and hides real behavioral gaps; 1-to-1 structured outcome assertions plus swap-expect mutation checks catch real mismatches immediately.
- Treating `ErrorKind::NotFound` on a tracked file as unreadable blocks every `yes` when a run deletes a file; distinguishing `deleted`, `binary`, and `modified` states from real I/O failures preserves fail-closed semantics without blocking deletions.

## Keep doing
- Pair every fixture playback harness with both swap-expect and rule-removal mutation tests.
- Keep `SUPPORTED_BLOCKS_V1_PIECE = 0` until the real daemon run loop (PR 10d) and live end-to-end runs pass.

## Open
- PR 10d: wire the daemon run loop (`impl DriverPort`, `blocks_v1_start`, `*_checked` transport calls, app-card writers, and remaining medium items) before PR 11 flips the piece-1 switch.
