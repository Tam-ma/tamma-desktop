---
schema: 1
kind: pr
pr: 852
title: Surface child-run waits inline in the chat thread and auto-scroll waiting cards
date: 2026-12-17
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

The benchmark run that motivated this used a build older than #836, which added the inline `BrainWaitCard` under `tamma_ai.waiting` notes. On current main three gaps remained that could leave a waiting question invisible or unanswerable in the thread:
1. A child sub-workflow's pending wait carried only its own `run_id`, which did not match the parent's `tamma_ai.waiting` `brainRunId`. `PendingHuman` now carries `root_run_id`, and `OrcRow` matches on either id while answering with the child's own `run_id`.
2. A live `tamma_ai.waiting` message waited up to 3 seconds for the next poll before loading waits. The projection now emits `brain.waits.refresh`, which `app-effects.ts` turns into an immediate `loadWaits()`.
3. `waitingRows()` ignored waiting rows with open waits, so `VirtualStream` never scrolled the card into view, including a second pause in the same run. It now tracks them and bumps `since` when a new wait id opens. 3 commits, 16 files.

## What we learned

Review found the first fix incomplete: the root run needed to post its own `tamma_ai.waiting` note for a child wait, so `has_waiting_descendant` was added to `brain.run.status`, `brain.run.pending` walks all descendants, and `ChatPlanner::status` reports `awaiting_human` when one is waiting. Auto-scroll for Brain waits is marked `onlyWhenAtBottom` so it never yanks someone reading history in a long thread. Emit the refresh from the live-batch path, once per batch and never during history replay, and sequence `loadWaits()` so a stale empty poll cannot overwrite a newer wait list.
