---
schema: 1
kind: pr
pr: 857
title: Engineer flow catalog spec and Epic D15 plan
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

A docs-only PR: product spec, architecture and Epic D15 (stories D15-1 to D15-26, waves 0
to 7) for a catalog of 120 jobs across Local, Lite and Full with 15 canonical
roles. A late addition from the owner was the `status-answer` job and a
Right-Pane Overview, which moved the counts from 16/39/119 to 17/40/120.

## What we learned

Counts must be changed everywhere at once: the last commit was only fixing a
section count and a wave label left behind by the bump. Owner rulings were
recorded as decisions rather than paraphrased, and several reassigned work
(for example, agent work steps moved off the orchestrator, ties go to the
orchestrator). One decision, a project-manager role, was withdrawn with a
question still open, so it is flagged to clarify before Wave 6 (D15-24).
Review pushed gates to be incremental per wave (the contract tests counted
per wave, with the final totals only at D15-24) and every story to carry a
measurable result and a failure case. Link sibling PRs (#855, #856) by number.
