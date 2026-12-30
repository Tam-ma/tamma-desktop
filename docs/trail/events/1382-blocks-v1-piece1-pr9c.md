---
schema: 1
kind: pr
pr: 1382
title: Unify blocks.v1 question answer path, open_card read, late-No routing, and stopped report semantics (PR 9c)
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Unified the `blocks.v1` question-answer path across `BlockDriver` and `service_ipc::blocks_v1_answer` so Person, Level, and Orchestrator answers all record rows in `blocks_v1_open_cards` and advance counters, resets, limits with `else`, state fields, and block endings through `BlockDriver::compute_transition_for_state` in one `IMMEDIATE` transaction. Migrated `blocks_v1_answers` to `answer_id TEXT PRIMARY KEY`, wired `record_no_to_text` / `clear_text_refusal_by_person_yes`, updated `blocks_v1.late_no` to take the `no` route (or `needs_words_for_no`) and record withdrawn/void words via `open_wish::record_open_wish_in_tx`, fixed `stopped` report `state: {}` and in-flight report preservation across `clear_accepted_report`, added transactional `void_reask` replacement cards (`new_card_id`), added `blocks_v1.open_card` across daemon/Tauri/`OrcRow.svelte`, added missing app-card button handlers and `BlockDriver::apply_pending_card_actions`, allowed `EndTheRun` on `ReportKept426`/`CannotAskNow`, and added real-HTTP `blocks_v1.answer` + `"Stop it"` e2e tests against the vendored `server.py`. Kept `SUPPORTED_BLOCKS_V1_PIECE = 0`.

## What we learned
- `blocks_v1_answers` keyed solely by `question_id` caused concurrent runs of the same flow (and repeated question visits) to overwrite each other; migrating to `answer_id TEXT PRIMARY KEY` keeps every answer intact.
- Pressing `"Stop it"` while an earlier non-`stopped` report is already in flight must preserve the in-flight report and keep `late_no_stop_pressed = true` after `clear_accepted_report` clears that earlier report, clearing `late_no_stop_pressed` only once a `stopped` report itself is accepted.

## Keep doing
- Drive end-to-end reference-server tests through the real `blocks_v1.answer` IPC path with real on-disk file mutations so transition, refusal, and re-ask semantics are verified together.

## Open
- PR 10b: case-by-case playback across all 22 app-side `messages/*.json` files with mutation-sensitivity proof, semantic 200-answer checks (showing `where_block_mismatch` rather than auto-ending on contradictions), and HTTP fault-injection tests before the piece-1 switch PR.
