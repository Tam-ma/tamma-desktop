---
schema: 1
kind: pr
pr: 1375
title: Add blocks.v1 piece-1 block driver, unified stop routing, and corpus playback
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `blocks_v1::driver::BlockDriver` walking server block definitions (`stages`, `routes`, `if`, `loops`, `set`, `reset`, and sub-`parts`) across `task`, `ask`, `look`, and `record` steps through `BlockRunner`'s single pre-step gate, with durable frame/loop/state snapshots persisted in `blocks_v1_driver_state`. Keyed `blocks_v1_sent_starts` by `(work_key, flow)` with `clear_sent_start`, added driver-managed `send_saved_report` with observer verification of `report_in_flight` persistence before transmission, unified Stop button (`SendEnd`) vs late-no "Stop it" (`SendStoppedReport`) routing in `one_move::next_outbound_action`, returned a `TryAgain`/`EndTheRun` card when `blocks_v1_refusals` cannot be read, verified `MESSAGES-HASH.txt` via SHA-256 over all 54 `messages/*.json` fixtures, assigned every message fixture explicitly to piece 1 (30), 2 (10), or 3 (14), and played all 91 piece-1 `valid/` + `held/` flows plus `valid/state.json` through `BlockDriver`. `SUPPORTED_BLOCKS_V1_PIECE` remains `0`.

## What we learned
- Unifying Stop button (`SendEnd`) and late-no "Stop it" (`SendStoppedReport`) in `one_move::next_outbound_action` eliminates drift between `one_move`, `restart_recovery`, and `runner`.
- Keying `blocks_v1_sent_starts` by `(work_key, flow)` prevents legacy fallback for the same work even when a retry generates a fresh `run_id`.
- Routing `look`, `record`, and sub-`part` transitions through `BlockRunner::check_pre_step_gate` keeps the pre-step gate strictly singular across every step kind.

## Keep doing
- Persist `report_in_flight` before invoking transport and verify ordering via an outside observer event pair (`ReportMarkedInFlight` -> `ReportTransmitted`).
- Keep every fixture in `messages/` explicitly assigned to its piece and hash-checked against `MESSAGES-HASH.txt`.
