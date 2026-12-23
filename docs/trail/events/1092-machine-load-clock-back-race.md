---
schema: 1
kind: pr
pr: 1092
title: The machine_load clock-back test holds on unknown memory
date: 2026-12-22
session: 4f6796bc-2ac4-483f-9fdc-0b1992b54eb5
agent: claude
---

## What happened
The clock-back test in `machine_load.rs` hung on CI (#1082). It moved the harness clock while the gate's second read was still running. The read timed out, memory was unknown, and the sample flow's `on_unknown memory: proceed` released the step, so `waited_out` never came. The test now holds on unknown memory and keeps the second read hung until the clock moves.

## What we learned
When a test drives a fake clock, any reader that has a deadline races the clock. Fix the order with a hang the test controls, and make the flow's unknown-value policy match what the test means to check.

## Keep doing
Prove a race with a forced-order red run before fixing it, then stress the fixed test.
