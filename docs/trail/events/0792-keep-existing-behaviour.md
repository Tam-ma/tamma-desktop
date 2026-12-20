---
schema: 1
kind: pr
pr: 792
title: Keep behaviour that already meets the request
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

All four reported gridcalc-sort runs needed a fix round after ask_completed
caught the same regression. The coder's checklist said a failed write must leave
no visible change, so it rejected edits, undo and redo on failure and rewrote
SPEC.md to match, although the code already kept the edit on screen and the
saved sheet intact. The planner now checks the current code first and marks
criteria already met with the constraint flag, naming a test that must pass
before and after. The coder is told to leave working code alone.

## What we learned

A checklist item written as an absolute rule makes an agent rewrite the spec to
justify a change. Scope it to committed data and its cached copies, and say what
unsaved work means once. A criterion that is only partly met is pinned by an
assertion inside the test for the new part, not by a separate passing test. The
three prompt tests failed on the old code and caught mutations to the planner,
fallback implementer and one-session instructions. The runtime effect was not
measured in a new benchmark run.
