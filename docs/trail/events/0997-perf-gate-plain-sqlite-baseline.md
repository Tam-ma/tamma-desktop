---
schema: 1
kind: pr
pr: 997
title: The store's append perf gate is held to plain SQLite on the same runner, not to 1,000 ev/s
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
`tamma-store::perf_gates` failed on release PR #992 (Windows job 156370183936): 529 events/s
against a floor of 1,000. Its append medians were normal (4.9 ms); one append stalled for 10.2 s.
The gate now compares the median append with the median plain SQLite insert of the same batch,
timed alongside it (within 25x + 5 ms), and allows one batch over 3 s instead of none.

## What we learned
- A store append in a test build costs 12 to 15 plain SQLite inserts, and that ratio barely moves
  on Windows, Linux or macOS runners (scratch runs 50678342189 and 50678898769).
- Throughput is an average, so one runner stall decides it. The old floor still passed with 20 ms
  added to every append on Windows; the median check fails it on all three.
- Windows runners stall the whole machine at times: an append took 3.56 s while a plain insert
  in the same run also took 2.6 s.

## Keep doing
Before choosing a factor against a baseline, measure the ratio on every runner kind. A guess of 8
failed every Windows run.
