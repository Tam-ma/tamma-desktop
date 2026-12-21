---
schema: 1
kind: pr
pr: 1032
title: Give every tamma-decide classification test the test walk budget
date: 2026-12-20
session: 461fc2d9-f28c-425e-b7b9-f47ac655f47e
agent: claude-code
---

## What happened
After the gridcalc tests (#1024), the same flake hit `review_pr155_round13` on #912: a git read
ran out of the shipped 150 ms walk deadline on a loaded runner, and `git diff` came out as
`shell.run`. Every tamma-decide integration test that builds a `MatchContext` now builds it
through one helper, `tests/support/walk_budget.rs`, with the 600 s test budget: 42 files,
116 call sites. `command_map_bench.rs` stays on the shipped 150 ms budget.

## What we learned
A flake fixed in one test file is a class, not a case: every test that builds the same context
on the shipped deadline can fail the same way. Fix it where the context is made, once.

A test about the deadline itself sets its own budget or cap after the helper, and that setting
wins; the helper is only the default.
