---
schema: 1
kind: pr
pr: 1018
title: tamma-decide's scaling checks run alone under nextest
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
On Windows CI, a scaling check (`assert_no_blowup`, time per run at n and 8n) measured `semis`
at 14.0 against a limit of 12. The work is linear: about 2× per doubling, measured on main and
on #947. On Windows the harness reads the wall clock (the thread CPU clock needs FFI, and the
workspace forbids unsafe code), so test processes starting beside one sample moved the ratio.
A nextest `scaling` group now runs those binaries' tests alone, and the harness refuses to run
outside that group. Scratch run 50692638728 under load on Windows: the old placement failed 3
of 6 rounds (max 15.6), the new one 0 of 6 (max 8.1).

## What we learned
- A ratio check is only as clean as its clock. With wall time, isolation is the lever, and it
  reduces flakes rather than ending them. A work counter would end them.
- A placement rule kept only in config drifts: the harness checks `NEXTEST_TEST_GROUP` itself,
  so a new binary that uses it fails loudly until it is added to the group.

## Keep doing
Before raising a growth limit, measure the growth on main and on the suspect change, and fix
the measurement if the work is linear.
