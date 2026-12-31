---
schema: 1
kind: pr
pr: 1390
title: "blocks.v1 piece 1 PR 10g: daemon caretaker, restart counter-reset parity, lost-start retry, dynamic seat+DPoP auth, visible refusal cards, binary yes-strip, and partial reset"
date: 2026-12-31
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Completed the daemon caretaker, auth, and recovery wiring for `blocks.v1` piece 1 while keeping `SUPPORTED_BLOCKS_V1_PIECE = 0`:

- **Restart `where` counter-reset parity (`crates/tamma-brain-client/src/blocks_v1.rs`, `crates/tammad/src/blocks_v1_loop.rs`):** Unified 409 recovery (`send_report_checked`) and restart recovery (`where_is_run_checked_with_pending_report`) on one shared `validate_and_apply_where_answer` helper so a pending report accepted before restart applies its route's counter resets cleanly without triggering a false `where_block_mismatch` card.
- **Dynamic per-request seat Bearer + DPoP auth (`crates/tamma-brain-client/src/blocks_v1.rs`, `crates/tammad/src/ipc/blocks_v1.rs`):** Added `DynamicRequestAuth` on `RequestAuth` and wired `BrainDynamicAuth` in `shared_run_loop` so every HTTP call fetches a fresh seat token and signs a fresh `(method, path)`-bound DPoP proof; signed-out returns `ReauthRequired` (`RetryLater`), never ending the run.
- **Lost-start retry and required `work_key` (`restart_recovery.rs`, `service_ipc.rs`, `blocks_v1_loop.rs`, `ipc/blocks_v1.rs`):** Persisted `request_json` on `blocks_v1_sent_starts`, required non-empty `work_key` on `blocks_v1.start`, reused existing pending `run_id`s on repeat presses, and added `retry_pending_starts` to resend unresolved starts with the exact same `run_id`.
- **Daemon caretaker (`blocks_v1_loop.rs`, `ipc/blocks_v1.rs`, `daemon.rs`):** Added `drive_open_runs_once` and `spawn_caretaker` wired at daemon startup (gated on `SUPPORTED_BLOCKS_V1_PIECE >= 1`) to sweep pending starts and open runs on startup, retry `RetryLater` with exponential backoff (never ending a run on timeout), wake immediately on `flow_store_connected`, and expose per-run `waiting_reason`.
- **Visible refusal cards (`service_ipc.rs`, `blocks_v1_loop.rs`):** Persisted `run_refused` cards on clear server refusals and `broken_form_ended` cards + `POST /v1/runs/end` on invalid/unsupported block definitions so refusals are never silent.
- **Binary file yes-strip and `GoOnWithoutIt` partial reset (`driver.rs`, `service_ipc.rs`):** Stripped `yes` when a card covers a non-UTF-8 binary file while still displaying the binary file entry, and reset `__partial__:<step>` on `AppCardAction::GoOnWithoutIt`.

## What we learned
- Sharing a single `validate_and_apply_where_answer` helper across 409 recovery and session-first restart `where` eliminates drift between the two recovery paths.

## Keep doing
- Keep `SUPPORTED_BLOCKS_V1_PIECE = 0` until live end-to-end window verification completes before PR 11.
