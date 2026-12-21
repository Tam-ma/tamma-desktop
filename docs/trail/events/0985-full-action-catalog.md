---
schema: 1
kind: pr
pr: 985
title: List every action in the flow catalog and say which ones a step can call
date: 2026-12-20
session: 461fc2d9-f28c-425e-b7b9-f47ac655f47e
agent: claude-code
---

## What happened
`flow-catalog.v1.json` listed only the actions a flow step can call. It now also lists every other
action of the action matrix, with `callable: false`, so the flow editor can show what Tamma can do
and what no step does yet. Each action has a description and a group, a step names the matrix
action its level comes from (`matrix_action`), and `levels` explains every level in four ranges. Titles and
levels come from the labels and the matrix that Settings uses. 19 matrix descriptions were rewritten in
plain words (matrix version 4); no level changed. `built_in` lists the ids of the workflows built into
Tamma, so the editor can show that refusal itself; the list and the lookup read one table.

## What we learned
Adding entries to a published list breaks readers that took the list to mean "all of these can be
used". The flow editor's release refused the new entries, so its reader had to ship first. A new
kind of entry needs a flag whose absence keeps the old meaning, and the readers checked before the
merge.

15 matrix actions list verbs that disagree with their `read_only` flag. Whether an action changes
something is read from the flag, never from the verbs.

The matrix's `about` texts are not internal: approval cards, the tutorial and this catalog show them.
Changing one means a version bump, regenerating `tutorial-levels.json`, and running
`scripts/act-events-table.py`. No test keeps that script's table current, and it had missed 7 actions.

Two flow steps can share one matrix action, so the matrix's description is not a step's
description.

After merging #954 (worktree steps), `flow_tooling::catalog()` also includes `WORKTREE_PRIMITIVES`
as `callable: true` steps (matching `INPUTS`, `FEATURES`, and `shared_flows::primitive()`), and
`flow-catalog.v1.json` plus `docs/spec/ACT-EVENTS-COVERAGE.md` were regenerated to include
`worktree.status`, `worktree.reuse`, and `worktree.create`.

## Open
- Actions and steps added by later pull requests: the file is regenerated when they merge.
