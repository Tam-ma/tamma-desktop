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
turn was dispatched or settled. The cap (4096 per account, a storage floor) evicts the oldest
session. A resumed turn records the deltas, with its cost on the turn and no per-model pricing;
models with no share this turn are dropped, and its token shares are not "unpriced models".

Round 2 (Fable) changed four things:
- A dispatched resume no longer removes the baseline. It marks it `unsettled`. If the turn is
  interrupted, or settles with no `total_cost_usd`, the next settled total minus the old
  baseline goes to the turn that settles, with the `includes_interrupted_turn` note. The ledger
  keeps all of the spend.
- Only a really lost baseline makes a turn unknown (no tokens, no cost, the
  `session_baseline_unknown` note, counted as estimated). That means an evicted baseline, one
  cleared by a credential change, a lower total, or any per-model counter below the baseline.
  A cost-only baseline (as builds up to 0.1.70 saved it) keeps the exact cost delta and drops
  only the tokens.
- A resume answered under another session id (a fork or a reset) may carry history. Its tokens
  are priced per model as an estimate with the `session_changed` note, and the new id is
  seeded.
- Failed turns' records carry `status` (`failed`, or `cancelled` when Tamma stopped the turn)
  and `error_code`. A failure with no outcome and no tokens records nothing.
- A resumed turn with an intact baseline but no `total_cost_usd` gets its own note,
  `session_total_not_reported`, not `session_baseline_unknown`. Totals count turns with
  `includes_interrupted_turn` and `session_changed`, and Desktop shows a line for each.

Desktop shows a run or row whose turns have no known cost as "cost unknown", never $0.00, and
notes turns whose session totals were lost.

## What we learned
- Claude's `result` is session-wide on a resumed session: `total_cost_usd` and every
  `modelUsage` entry (its tokens and its `costUSD`) span earlier turns. The driver takes the
  max of each top-level `usage` bucket and the `modelUsage` sum, so top-level tokens are
  cumulative too.
- "Newest thread of the lineage" is not "the session that will be resumed". Workflow steps
  resume their own sessions (`resume_session_if_same`) while other roles start new ones in the
  same lineage. The hub has no signal that a run has finished.
- `HubState` has no `deny_unknown_fields`, but a field whose value changes shape breaks the
  whole file for older builds: 0.1.70 reads `claude_cost_totals` as plain costs, and
  `serde_json::from_value` fails on objects, so the hub would not open after a downgrade. The
  full baselines go under a new key (`claude_session_totals`). The old key is still written in
  its plain-cost shape (a flattened `SavedState` wrapper at save time), so a downgraded build
  keeps exact cost baselines. It is read leniently: values of another shape are skipped.
- A model can have several `model_usage` entries (a costed one and an uncovered remainder, or
  one that only streamed). Baselines and shares sum them per model, and a model missing from a
  turn is no counter restart.
- One Claude process can emit several `result` frames in one turn (a queued steer runs as a
  follow-up). A real capture (`tests/fixtures/claude-two-results.jsonl`) shows that
  `total_cost_usd` and every `modelUsage` entry are running totals across those results, while
  top-level `usage` is per result. The driver keeps the last result's raw totals as
  `TurnOutcome::session_report`, and baselines come only from it; summing results' `modelUsage`
  inflated the baseline. The CLI also reports `model_usage_since_last_result` and
  `result_index`. Exact per-model cost differences are TAM-156.
- The capture needed a real account: a throwaway `CLAUDE_CONFIG_DIR` has no sign-in. It ran on
  the account folder by a recorded exception, with `--no-session-persistence`, no tools, no MCP
  servers and one process. The command line is kept with the raw capture.
- `state.json` is pretty-printed: 4096 baselines are 1.4–2.3 MiB per account. Baselines are
  dropped after 30 days untouched (Claude Code's default transcript retention); moving them
  out of `state.json` is TAM-157.
- Cost tests should build outcomes with `claude_result_from_value` from a real `result` frame
  with cumulative numbers. Scripted outcomes with no `modelUsage` hid all of this.

## Open
- Protecting the sessions of a still-active run from eviction needs a run-finished (or
  run-active) signal from tamma-workflows to the hub (TAM-152, 0.1.72). Today a session is
  evicted only after 4096 other sessions on its account have had a turn since its own last
  turn.
