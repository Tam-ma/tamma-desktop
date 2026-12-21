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
the burst: plain SQLite that flushes every commit, on its own thread, inserting every 50 ms. For
an append of a second or more, the canary's gap inside it (if 500 ms or more) is taken off before
the stall-storm checks, never below the median append. So a stall the host shared only in part
still counts the rest. More than 5% of the batches with a stall taken off fails the burst
(issue #1026). At 10 ms the canary's own flushes slowed the appends; 50 ms didn't.

## What we learned
- The plain inserts timed between appends cover about a twentieth of the burst, so a host stall
  almost always lands on an append. Their worst time says nothing about whether the host stalled.
- A baseline only shows a host stall if it is running for the whole time being judged.
- A canary that flushes to disk loads the disk it watches: measure the gate with it on before
  choosing its pace.

## Keep doing
Give every excuse a bound: here at most 5% of the batches, so a store that blocks the whole disk
again and again can't hide behind the canary.
