---
schema: 1
kind: pr
pr: 1016
title: Held tool call timeout and recovery tests prove their bounds by order, not runner speed
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
Main's macOS coverage job failed three runs in a row on two `held_tool_call.rs` tests (#1014).
One read the task inbox right after the caller's 80 ms timeout answered, while the worker that
cancels the task could still be running. The other checked `wall < 550 ms` around sleeps standing
in for a slow worker and reader, and coverage took 618–678 ms. The first now waits for the
worker's "done". The second holds the worker and the reader on channels and requires the answer
while both are held. Scratch run 50696299830: with a late worker, the old order failed 3/3 with
main's message on Linux and macOS, and the new order passed 10/10.

## What we learned
- A caller that returns at its timeout leaves its worker cleaning up. Read the worker's effects
  after it returns, not after the caller does.
- Coverage instrumentation turns every wall-clock assert into a flake. It is the slowest runner
  CI has, so a test that passes there by luck is not proven.
- A timeout that only has to outlast a thread start, or a worker opening its ask, gets a 1 s
  timeout: a generous floor for the slowest runner. The held ask is rolled back when the
  caller already gave up, so an 80 ms timeout could leave no bookmark to check.
- A test that proves order no longer catches a deadline that grew too long. Pin the length
  where code computes it (`recovery_deadline`, the commit grace plus 250 ms) with a unit
  assert that reads no clock.

## Keep doing
Prove "does not wait for X" by holding X and answering while it is held (as #1010 did). Prove
"cleans up" by waiting for the cleaner's own completion signal.
