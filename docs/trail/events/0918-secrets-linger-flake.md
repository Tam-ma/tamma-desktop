---
schema: 1
kind: pr
pr: 918
title: Bound the secret-pipe linger test from before the last read
date: 2026-12-19
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
`secrets::tests::a_delivered_value_ends_only_once_read_and_a_moment_after` failed on Linux CI
(run 50544760472, on #907, which does not touch tammad) with "the writer closed before the value
was read". The writer starts `fifo::LINGER` when `FIONREAD` on its watch end reads 0, which is
during the reader's draining `read` at the earliest. The test took its bound after that read
returned, so a deschedule in between moved the bound later than the drain, and an on-time close
fell inside it. The fix takes the bound before the last read starts. The product was right.

Reproduction: plain CPU load on a 28-core Mac never triggered it (300 sequential runs with 112
hogs, 1120 parallel runs with 56 hogs, all passed). An uncommitted sleep after the last read
did: on main, 60 ms and longer always failed, and a random 0-99 ms stall failed 155 of 300.
With the fix, 0 of 300 failed, and 0 of 1120 uninjected parallel runs.

## What we learned
In a "nothing happens before T + window" check, T must be a lower bound on the event (taken
before the call that causes it) and the check time an upper bound (taken after the call that
observes it). Here the check side was already right; only the lower bound was taken late.
The two sibling tests take `start` before the call whose hold and delete come later, so they
were already correct.

## Keep doing
Reproduce timing flakes by injecting a stall at the suspected deschedule point when load alone
won't trigger it on macOS; it gives deterministic before/after counts.
