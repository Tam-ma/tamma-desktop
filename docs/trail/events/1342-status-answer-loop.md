---
schema: 1
kind: pr
pr: 1342
title: Exclude status-answer sub-threads from Overview status fingerprint
date: 2026-12-27
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Leaving the Overview pane open caused `status-answer` to re-run every ~1.5 seconds (~28 events per run, zero AI calls). `overviewStatusFingerprint` skipped `status-answer`'s own `workflowRuns` (`isStatusAnswerRun`), but still included `status-answer`'s 5 spawned `subThreads`, so every status check changed its own fingerprint and immediately scheduled another check. `overviewStatusFingerprint` and `buildOverviewModel` now exclude `workflowRuns`, `subThreads`, `decisions`, and `completions` belonging to any `status-answer` run or any `workflowId` recorded by `StatusAnswerStore`, with closed-loop tests through `applyStoredEvents`.

## What we learned
A unit test on the fingerprint function alone missed the loop because `status-answer` emits `SUBTHREAD.SPAWN.RECORDED` / `SUBTHREAD.STATUS.CHANGED` events in addition to `WORKFLOW.RUN.*`. Testing the full event-projection path (`applyStoredEvents` → `overviewStatusFingerprint` → `StatusAnswerStore.nextAsk`) catches self-triggering loops immediately.
