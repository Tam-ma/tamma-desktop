---
schema: 1
kind: pr
pr: 1027
title: An append stall is excused only when a canary on the same disk stalled too
date: 2026-12-21
session: 827a3485-da42-4622-80c9-09e1a7293370
agent: claude-code
---

## What happened
`tamma-store::perf_gates` failed twice on Windows, on the same main, six minutes apart (#954 job
156457125293, #922 job 156458016377). In each run two appends took 4 s or more (11.1 s and
4.4 s; 14.7 s and 4.2 s). The plain SQLite inserts beside them stayed under 1 s, and the append
medians were normal. Nothing in the store had changed since #997. A canary now runs through
the burst: plain SQLite that flushes every commit, on its own thread. An append of a second or
more is excused from the stall-storm checks when the canary finished nothing for at least half
of it. More than 5% of the batches excused fails the burst (issue #1026).

## What we learned
- The plain inserts timed between appends cover about a twentieth of the burst, so a host stall
  almost always lands on an append. Their worst time says nothing about whether the host stalled.
- A baseline only shows a host stall if it is running for the whole time being judged.

## Keep doing
Give every excuse a bound: here at most 5% of the batches, so a store that blocks the whole disk
again and again can't hide behind the canary.
