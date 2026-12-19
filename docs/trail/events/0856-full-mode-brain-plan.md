---
schema: 1
kind: pr
pr: 856
title: Spec, architecture and Epic D14 plan for Full-mode Brain-driven flows
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

A docs-only PR covering all 49 rows of the Full-mode hardcoded-decisions audit
(46 moved to Brain, 3 kept as facts, none left for the owner). It first took
the epic number D13, then was renumbered D14 because #855 had reserved D13.
Two owner decisions closed it: Brain decides ask-or-run, with Desktop
enforcing only safety invariants and reporting the dial, and the weekly
hygiene cron was dropped for a check on each pull.

## What we learned

Ten review rounds were mostly about wire-level detail that a diagram hides:
validate every count and the autonomy dial with explicit bounds and reject
out-of-range values rather than clamp; keep a local-only failure reason out
of the receipt; one receipt shape must be accepted identically by Desktop,
the gateway and the Brain cell. For stop and cancel, the guard must also be
re-checked before a transport retry resends a request, and a cancel must
promote queued pulls for other devices. Check docs/sprint-status.yaml for
epic numbers taken by parallel PRs before choosing one.
