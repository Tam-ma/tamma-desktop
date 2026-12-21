---
schema: 1
kind: pr
pr: 999
title: The held-tool-call contention test proves the allow skips the write lock by order, not by a 150 ms clock
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
`held_tool_call_sqlite_contention_never_delays_an_allow_and_refusals_still_win` failed on #934
(Windows job 156377171301) because `overTarget` was true. That is a report field: it says the
decision took longer than its 100 ms target, and it never changes the answer. The test now holds
the write lock until the allow has come back, then checks the lock was still held. `overTarget` is
only required to be recorded. Scratch run 50681345167: 20 of 20 passes on Windows and Linux; with
the allow made to take the writer first, the test fails on both.

## What we learned
- An allow that waits on a held SQLite write lock doesn't hang: after the 5 s busy timeout it
  errors and comes back as a deny. A test for "doesn't wait" has to check the answer as well as
  the order.
- A field that reports a target miss is not a check. Asserting it on CI turns runner speed into a
  failure.

## Keep doing
Show "doesn't wait" by holding the resource until the answer is back. Keep the hold bounded, and
release it from a dropped sender, so a regression fails the test instead of hanging it.
