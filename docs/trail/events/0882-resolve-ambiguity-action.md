---
schema: 1
kind: pr
pr: 882
title: Gate requirements questions with the orc.resolve.ambiguity action
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Added orc.resolve.ambiguity to the action matrix (version 3): shipped at level
101 (always ask), with a new min_level floor of 100, so the Orchestrator may
answer requirements ask-stage questions only at Full Auto, and the owner could
never set it lower. The requirements driver evaluates it, records actionKey and
decision on REQUIREMENTS.RUN.WAITING, and rejects Orchestrator answers at the
ask stage. Settings gets a two-choice control, and a local daemon override store
backs it. Coding and debugging waits and the approve stage are unchanged.

## What we learned

The local override store is a stopgap, so it was restricted after review to
actions that declare min_level; any other action is refused on write, ignored on
read and dropped at startup. Without that, a hand-written entry could lower any
of the other 60 always-ask actions. The floor must be enforced on write, on
read (clamping a stored lower value) and when resolving the threshold.
The generated ACT-SITES files conflicted with main during a merge; take theirs,
then regenerate.
