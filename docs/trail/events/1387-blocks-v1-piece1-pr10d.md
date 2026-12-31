---
schema: 1
kind: pr
pr: 1387
title: blocks.v1 piece 1 PR 10d — daemon run loop, app-card writers, last-answer effect, and safety fixes
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Implemented the daemon-side `blocks.v1` piece-1 run loop (`tammad::blocks_v1_loop::BlocksV1RunLoop` and `DaemonDriverPort`), authoritative app-card writers (`persist_app_card_for_outcome`, `persist_where_mismatch_card`), durable `blocks_v1_run_expectations`, daemon-derived `last_answer.effect` in `blocks_v1.open_card` + `OrcRow.svelte`, separate `last_app_action` on `PersistedDriverState`, and three card/handover safety fixes (passing `private_values` into `persist_open_card_on_conn`, requiring both an existing parent directory and a `blocks_v1_deleted_files` record to treat a missing file as deleted, and clearing `blocks_v1_orc_handovers` atomically on person answers to flow questions, points cards, or failed-step cards). `SUPPORTED_BLOCKS_V1_PIECE` remains `0`.

## What we learned
- `DaemonDriverPort::live_work_snapshot` cannot re-enter `Workflows`'s internal SQLite write mutex while `BlockDriver` holds `&mut Connection`; opening a separate read-only WAL connection via `compute_live_work_snapshot_readonly` computes the exact same digest as person cards without any deadlock or extra crate dependency in `tammad`.
- Clearing an accepted report before `init_or_resume_block` would hide `pending_report.is_some()` from the block-number transition check; running `init_or_resume_block` first preserves the mismatch gate and keeps saved work/report intact when the server returns an unexpected block number.

## Keep doing
- Persist `LocalRunExpectation` in SQLite alongside every accepted block/report rather than keeping it only in memory.
- Keep app-card action words in `last_app_action` completely separate from flow option names in `last_chosen_option`.
