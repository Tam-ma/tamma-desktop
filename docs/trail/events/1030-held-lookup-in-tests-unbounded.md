---
schema: 1
kind: pr
pr: 1030
title: Tests read held decisions without the 250 ms bound
date: 2026-12-21
session: 570c631a-5c42-4347-b40c-a4c686237ee6
agent: claude-code
---

## What happened
On Windows, `a_pending_handshake_denial_on_a_held_call_is_written_before_it_is_answered` failed
with `None` on two unrelated branches (#1029). The denial was written; the test read it with
`lookup_held_tool_decision`. That gave `read_bounded` 250 ms, and `read_bounded` answers `None`
at its deadline. A test that holds the bounded reads' connection for 600 ms showed it red. Six
test assertions now read through `held_tool_decision_for_tests`, which shares the row decoding
with the production lookup, waits up to 30 s, and fails with an error when the read doesn't
finish. The 250 ms wrapper had no other callers, so it was removed. The gate's own bounded read
is unchanged.

## What we learned
- A bounded read that answers "nothing" on timeout must never back an assertion that something
  was written. On a loaded runner, "not read in time" looks like "absent".
- A slow read is reproduced by holding the connection it waits for, not by hoping for load.

## Keep doing
Tests assert through reads that tell a timeout apart from an absent row.
