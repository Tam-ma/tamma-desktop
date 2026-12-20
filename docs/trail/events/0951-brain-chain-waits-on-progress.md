---
schema: 1
kind: pr
pr: 951
title: Brain chain waits give up on a stalled daemon, not on a fixed total time
date: 2026-12-20
session: b8c0ca20-df80-44ab-bf42-dee4253b22d4
agent: claude-code
---

## What happened
`cloud_cancel_stops_active_child_provider_turn` failed once on a loaded Windows
full-workspace runner with "child never started". It gave the whole chain from an approved
proposal to the child's provider turn a fixed `common::WAIT` of 5 s. On passing Windows runs
on main the test already took 7.7 to 10.4 s in total, so the budget had almost no headroom.
Every other chain wait in `tests/brain.rs` had the same fixed total. They now use `Progress`,
which gives up only when the event store's head (read through `events.replay` with
`limit: 1`) has not moved for `WAIT`. The child-start wait also fails at once if the
workflow ends before the child starts. `common::WAIT` is unchanged.

## What we learned
- A wait for a chain of daemon steps should time a stall, not the whole chain. On a loaded
  runner each step is slower and the total grows. A broken chain stops writing events, so a
  stall check still fails within `WAIT` of the last step.
- Before calling a timeout too tight, read the test's duration on passing CI runs. Here the
  passing durations showed the 5 s budget was nearly used up even when the test passed.

## Keep doing
A new wait in `tests/brain.rs` for something several daemon steps away uses `Progress`
(`ensure_moving` in the loop), not `tokio::time::timeout(WAIT, ...)`.
