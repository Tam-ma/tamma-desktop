---
schema: 1
kind: pr
pr: 909
title: Overview status lines come from the status-answer flow; tasks grouped by person and by role (D15-26)
date: 2026-12-19
session: 4ce425d9-72e4-4f56-9ab8-ff2e385e81d5
agent: claude-code
---

## What happened
The Overview's status lines claimed to be "live status-answer" but were built from Desktop's own
projection (`buildStatusSummary`); nothing called the #894 flow. A new tammad method
`workflow.status_answer` runs the flow and returns sourced claims and stale items, and the old
local derivation is gone. Current tasks gained By person / By role grouping. The PR took four
review rounds.

## What we learned
- A comment saying where data comes from is not evidence; the gap check against `main` found the
  status lines had the wrong source entirely.
- Round 3 found that a back-off that only gates asks can turn into a stop: once `nextAsk` returned
  null during the back-off, nothing re-armed a timer, so a failed ask followed by a quick
  reconnect never retried. The fix returns the remaining wait so the caller arms a timer; a
  back-off has to be a floor, not a stop.
- A status check must not count as project activity: status-answer runs are left out of the
  tree, queue, task groups, change check and sidebar status, or each check would trigger the
  next.
- Only an allow-listed `details` (run id, state) crosses from the daemon error to the UI, so
  "Open that run" works without leaking other error data.

## Open
- Status statements stay English in Arabic until status-answer emits structured codes.
- Old status-answer runs are never pruned; workflows have no delete path and events are
  append-only.
