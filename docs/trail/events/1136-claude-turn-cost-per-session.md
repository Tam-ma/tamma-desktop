---
schema: 1
kind: pr
pr: 1136
title: A resumed Claude turn records its share of the session's cost and tokens, never the session's totals
date: 2026-12-23
session: 27d990d7-6fdf-4f9b-85b2-dcf259620266
agent: claude-code
---

## What happened
Benchmark finding 6. A developer turn resumed its Claude session after architect turns in
other sessions of the same run. It recorded the session's running total ($4.045698 and
$4.299162) as its own cost, when the real costs were $0.646595 and $0.253464. The run's total
was overstated by $7.44.

The hub keeps each session's previous totals so it can turn Claude's session-wide numbers into
a turn's share. Its cleanup, though, kept only each workflow lineage's newest thread. All roles
of a run share one lineage, so the architect's new session evicted the developer's baseline.
With no baseline, the hub used Claude's per-model `costUSD`, which is also the session's
running total.

The review (Fable, round 1) found three more problems: the cap evicted by session id; tokens
were session totals too, so the estimate fallback inflated cost in another bucket; and
resumed multi-model turns priced cumulative per-model tokens.

Now each session keeps its cost total, its per-model tokens and the order in which its last
turn settled. The cap evicts the oldest session. A resumed turn records the deltas, with its
cost on the turn and no per-model pricing. A resumed turn with no known baseline, or with no
`total_cost_usd`, records no tokens and no cost, carries the `session_baseline_unknown` note,
and counts as estimated. That includes a failed turn: every failed turn's record now carries
`status` and `error_code`, so no turn drops out of the ledger.

## What we learned
- Claude's `result` is session-wide on a resumed session: `total_cost_usd` and every
  `modelUsage` entry (its tokens and its `costUSD`) span earlier turns. The driver takes the
  max of each top-level `usage` bucket and the `modelUsage` sum, so top-level tokens are
  cumulative too.
- "Newest thread of the lineage" is not "the session that will be resumed". Workflow steps
  resume their own sessions (`resume_session_if_same`) while other roles start new ones in the
  same lineage. The hub has no signal that a run has finished.
- Cost tests should build outcomes with `claude_result_from_value` from a real `result` frame
  with cumulative numbers. Scripted outcomes with no `modelUsage` hid all of this.

## Open
- Protecting the sessions of a still-active run from eviction needs a run-finished (or
  run-active) signal from tamma-workflows to the hub (TAM-152, 0.1.72). Today a session is
  evicted only after 256 other sessions on its account have settled a turn since its own last
  turn.
