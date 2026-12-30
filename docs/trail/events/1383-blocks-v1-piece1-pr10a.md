---
schema: 1
kind: pr
pr: 1383
title: Add blocks.v1 semantic HTTP 200 consistency checks, AskWhere outcome, and HTTP fault-injection tests (PR 10a)
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `check_server_answer_against_local_record` and `raw_server_fingerprint` beside `parse_blocks_v1_200_answer` in `crates/tamma-brain-client/src/blocks_v1.rs` covering all four semantic consistency checks (report route reachability, `state` vs run input names, `partly` array required on `write_text`/`change_files` non-check tasks, and exhausted outer counters staying in `at_limit` unless reset), returning `ContradictionShowMismatchCard` without auto-ending the run. Mapped `409 not_this_step` and `409 already_answered` to `RunsCallOutcome::AskWhere`, added loopback-only fault injection to `http_wrapper.py` and `blocks_v1_piece1_pr10.rs` (502 HTML, dropped report reply + restart + idempotent resend, `where` mismatched block number, and 409 `AskWhere`), and renamed `blocks_v1_piece1_pr8b2.rs:557` to `piece1_messages_fixtures_schema_and_side_manifest`. Kept `SUPPORTED_BLOCKS_V1_PIECE = 0`.

## What we learned
- In the vendored reference schema (`actions.json` / `check.py`), writing tasks are specifically non-check `task` stages with `work` in `{"write_text", "change_files"}` and `partly` is always a JSON array.
- Keeping semantic 200-answer contradictions as a mismatch card rather than auto-ending prevents false-positive run termination.

## Keep doing
- Use raw-server canonical SHA-256 fingerprints before cleaning/numbering for any later comparison.

## Open
- PR 9d: close all 0–13 items from the PR 9c review (`reads` "not made", route-derived `is_yes`, true last-answer late-No, `begun` reset + in-lock read, "Stop it" vs report-out semantics, non-destructive "Take the part"/"Go on without it", concrete button behavior, and flow texts on cards).
- PR 10b: full case-by-case playback across all 22 app-side `messages/*.json` files with mutation-sensitivity proof before the piece-1 switch PR.
