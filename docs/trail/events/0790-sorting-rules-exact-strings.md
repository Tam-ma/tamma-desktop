---
schema: 1
kind: pr
pr: 790
title: Keep sorting rules separate from exact strings in work briefs
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

The GRID-112 brief took 59.9 s, then another 60.0 s after
ASKED.EXACT_STRING_CHANGED. The planner copied =B2*C2 exactly, but the same
expected field described case-insensitive sorting a few sentences earlier. The
checker applied that rule to the formula and demanded a rewrite. The planner is
now told to put sorting in behavior and the literal in expected, and the checker
masks literals before scanning for case instructions.

## What we learned

A checker that looks for weakening wording must not scan the values it protects:
=UPPER(A1) or Showcase tripped it through their own letters. Review ran five
rounds, each finding a new way to hide a case instruction (invisible characters,
accents, flags, Greek or Cyrillic lookalikes, negation). Scan a normalised copy,
compare literals on the original. The tests assert both outcomes: the recorded
field still needs one repair, a split draft passes in one call. Gains were
measured only by local replay, not a timed model run.

## Open

Misses are tracked in TAM-103, TAM-104, TAM-105 and TAM-106. verified_done
looked slower on this branch, 39.2 s against 35.9 s median, yet its traces never
enter the changed code, so the gap looks like load, not the change.
