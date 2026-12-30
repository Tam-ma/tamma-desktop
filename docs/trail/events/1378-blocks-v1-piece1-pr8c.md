---
schema: 1
kind: pr
pr: 1378
title: Canonical box/step names, full step brief, unusable reply accounting, and fail-closed ask defaults (PR 8c)
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Hardened `BlockDriver`, `BlockRunner`, `step_progress`, `safety`, and `choice_with_words` (keeping `SUPPORTED_BLOCKS_V1_PIECE = 0`):
- Enforced canonical `box/step` (and `box/part/step`) step names inside `BlockDriver` for results, tries, record notes, open points, and AI starts, and verified cross-block isolation and `reads` resolution against `valid/two-steps-of-one-name.json`.
- Wired full step brief assembly (`role`, `uses`, `done_when`, `acceptance_checks`, `brief`, `request`, `reads` or all prior task/look results oldest-first, `record` notes, own last result for tasks, open points with reasons, failed/blocked try reasons, person words newest-first, changed files for checks, and project areas with `"The areas can't be listed"` fallback).
- Persisted `look` step results atomically in `blocks_v1_texts` with driver state.
- Mapped missing or unknown option words on AI replies to `AiStepReply::Unusable` (keeping any produced text, counting the try, and persisting cleaned `last_failed_reason`), with default `max_retries_after_first = 2` (3 starts in all).
- Made `DriverPort::work_is_showable` default to `false` and `live_work_snapshot` default to `None` (rejecting `yes` when live state cannot be verified), made `extract_markdown_headings` ignore `#` inside fenced code blocks, and disambiguated colliding cleaned headings with `" (2)"`.
- Added `docs/trail/events/1377-correction.md` clarifying fixture playback coverage in PR #1377.

## What we learned
- In `blocks.v1`, check steps use `"kind": "task"` with a `"check"` object, and tool permissions live under `"allowed_tools"` (`"read"`, `"edit"`, `"run"`). Reading the real `valid/two-steps-of-one-name.json` fixture caught both before opening the PR.
- `DriverPort` defaults that return `true` or fall back to SQLite alone silently weaken approval safety; fail-closed defaults force every real and test adapter to supply real live-workspace snapshots.

## Keep doing
- Always inspect real fixture files (`valid/*.json`, `messages/*.json`) before finalizing driver field lookups.
