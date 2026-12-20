---
schema: 1
kind: pr
pr: 1011
title: A check that runs out of time says so, and the step's refusal names it
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
`feature_e2e` failed when the implement step's `git diff --check` was refused as "Outside the
approved project worktree or commands." Under load the matcher's git index scan reached the
gate's 15 ms walk deadline and failed closed, so the read became `shell.run` (85), out of
scope. The refusal then classified again with its own time and fell through to the generic
text. The matcher now records which check stopped (`OutOfTime`), `Classified` carries it, and
the refusal says time ran out, from the classification that refused. Part 1 of #1008.

## What we learned
- A walk deadline shared across one classification turns load into a fail-closed answer that
  looks like a property of the call. Report time-outs as their own fact.
- Each classification gets a fresh `PathEvalState`; a per-request fact must live on something
  the clones share.
- A refusal message computed by a second classification can disagree with the decision. Pass
  the refusing classification.

## Keep doing
Test time-outs with a deadline already in the past (zero cap or `Instant::now()`), never with
load or sleeps.
