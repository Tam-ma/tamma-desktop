---
schema: 1
kind: pr
pr: 1380
title: Daemon-authoritative blocks.v1 open cards, minimal 4-field answer IPC, app-card action table, and full late-No reversal (PR 9b)
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Made the daemon the single authority for every open `blocks.v1` card while keeping `SUPPORTED_BLOCKS_V1_PIECE = 0`:
- Added `blocks_v1_open_cards` (`service_ipc::ensure_tables`, wired in `db.rs`) where the daemon records every open card's `run_id`, `card_kind`, `question_id`, canonical `step_id`, `reads`, `shown_version`, `shown_digest`, `shown_open_points`, `work_showable`, button definitions, and pre-answer `PersistedDriverState`.
- Reduced `blocks_v1.answer` (`AnswerParams`, `#[serde(deny_unknown_fields)]`) to ONLY `{ card_id, button_id, tick_checked, words }`; removed caller-supplied `is_yes`, `work_showable`, `shown_*`, `live_*`, `step_id`, `next_step`, `private_values`, `last_question_id`, and `late_no_stop_report_json`.
- Added daemon-owned `blocks_v1_private_values` and `blocks_v1_live_work` reader hooks on `Workflows`, an exhaustive `(card_kind, button_id) -> AppCardAction` table (`service_ipc::resolve_app_card_action`), daemon-built `stopped` reports on `LateNoStopIt`, and full late-No reversal (deleting any last answer regardless of `is_yes`, recording a durable refusal, reopening settled points, and restoring driver state across restarts).
- Updated `OrcRow.svelte` / `BlocksV1Card.svelte` to prevent double-clicks while submitting, render daemon feedback on the card, and route `"No, not this: end the run"` through `blocks_v1_late_no`; updated `private_value_found` to `"Try again"` / `"End the run"`; made `blocks_v1_report` reject unknown runs; and restricted waiting-report block-number advancement to `saved + 1`.

## What we learned
- Any approval or refusal endpoint that trusts window-supplied `is_yes`, `live_*`, `shown_*`, or `private_values` lets a stale card compare against itself or bypass checks. Persisting the open card server-side and accepting only `{ card_id, button_id, tick_checked, words }` closes the entire class of bugs at once.
