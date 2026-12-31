---
schema: 1
kind: pr
pr: 1392
title: blocks.v1 piece 1 PR 10i — open-card waiting gate, transient provider waits, account isolation, and raw-hash comparison
date: 2026-12-31
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Hardened the `blocks.v1` piece 1 caretaker, open-card lifecycle, transient provider waits, account isolation, raw-hash comparison, and stop/message ordering while keeping `SUPPORTED_BLOCKS_V1_PIECE = 0`:
- Added an unanswered-open-card waiting gate in both `BlocksV1RunLoop::tick_run` and `pre_start::check_and_record_ai_start_inner` so caretaker sweeps preserve open card IDs and never restart failed-step AIs or resend refused reports.
- Added `AiStepReply::Waiting` / `RunnerStepOutcome::WaitingForProvider` / `DriverOutcome::WaitingForProvider` so transient network, rate-limit/exhausted, or sign-out errors return `RetryLater` without consuming a failed try.
- Registered local run state on refused starts, freed pending start slots on final refusal, surfaced refusal codes on `status_line`, and allowed `"end_the_run"` on `broken_form_ended`.
- Added per-run owning `account_id` tracking in `blocks_v1_run_local_meta` with account-switch `where`-cache clearing, and removed caller-supplied `server_url` override from `blocks_v1.start`.
- Kept `report_may_be_out = false` on 426 / 401 / 403 `/report` replies, compared raw baseline SHA-256 before cleaning/UTF-8 checks, preserved finished AI results when a person message arrives, saved stop/late-no before cancelling live AI steps, and updated `OrcRow.svelte` / `blocks-v1.ts` for `earlier_state_unknown`, `display.reason`, and `already_answered` refresh.
- Added `crates/tammad/tests/blocks_v1_pr10i.rs` including the 3-sweep open-card test.

## What we learned
- Comparing raw file SHA-256 against the sealed baseline before cleaning or UTF-8 validation prevents untouched binary or unclosed-PEM project files from making every card unshowable.
- Persisting `blocks_v1.stop` and `blocks_v1.late_no` in SQLite before cancelling live AI tokens avoids a race where a concurrent tick reads the unstopped state and starts a new turn after cancellation.

## Open
- Remaining `blocks.v1` piece 1 hardening PR (10j: remaining diff/process/concurrency/playback/A–K tests and `can_be_finished`), live window end-to-end verification, and PR 11 (`SUPPORTED_BLOCKS_V1_PIECE = 1` switch flip).
