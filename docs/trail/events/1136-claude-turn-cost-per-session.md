---
schema: 1
kind: pr
pr: 1136
title: A resumed Claude session keeps its previous total while other sessions of the run take turns
date: 2026-12-23
session: 27d990d7-6fdf-4f9b-85b2-dcf259620266
agent: claude-code
---

## What happened
Benchmark finding 6. A developer turn resumed its Claude session after architect turns in
other sessions of the same run. It recorded the session's running total ($4.045698 and
$4.299162) as its own cost, when the real costs were $0.646595 and $0.253464. The run's total
was overstated by $7.44. The hub keeps each session's previous total so it can turn Claude's
cumulative `total_cost_usd` into a per-turn delta. Its cleanup, though, kept only each
workflow lineage's newest thread. All roles of a run share one lineage, so the architect's new
session evicted the developer's baseline. With no baseline, the hub used Claude's per-model
`costUSD`, which is also the session's running total. Cleanup now keeps every resumable thread.
On a resumed session the per-model costs are dropped: a turn costs the delta, or a token
estimate when the previous total is unknown.

## What we learned
- Claude's `result.modelUsage` is session-cumulative on a resumed session: its `costUSD` and
  token counts both span earlier turns. Only `total_cost_usd` minus the kept previous total is
  per-turn.
- "Newest thread of the lineage" is not "the session that will be resumed". Workflow steps
  resume their own sessions (`resume_session_if_same`) while other roles start new ones in
  the same lineage.
- The earlier fallback test used a scripted outcome with no `model_usage`, so it never saw the
  real shape. Cost tests should build outcomes with `claude_result_from_value` from a real
  `result` frame.

## Open
- Token counts on resumed Claude turns are session totals: the driver takes the per-bucket max
  of `usage` and `modelUsage`. This inflates recorded tokens and the fallback estimate.
