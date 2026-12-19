---
schema: 1
kind: pr
pr: 896
title: Fix a Windows flake in the probe worker cap test
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

`persistent_stall_caps_outstanding_helpers_and_fails_closed_fast` kept failing
on the Windows daemon and core job (seen on #788 and #864) with the count of
started workers at 3 where 4 was expected. The cap itself held: the active
count was 4 and no extra worker was spawned. The test fills the pool with four
stalled workers on a 25 ms timeout, and a worker counts itself only once its
thread runs, so on a loaded runner the last one started after its timeout had
already returned.

## What we learned

A slot is taken when the worker is spawned, but the worker's own counter moves
only when its thread is scheduled. Do not read the counter right after spawning
under a short timeout. The fix waits up to 5 s for all four to have started and
leaves every assertion and the production code unchanged, so the later count
measures only spawns past the cap.
