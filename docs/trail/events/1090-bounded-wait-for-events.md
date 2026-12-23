---
schema: 1
kind: pr
pr: 1090
title: Event waits in workflow tests end with what was recorded
date: 2026-12-22
session: 4f6796bc-2ac4-483f-9fdc-0b1992b54eb5
agent: claude
---

## What happened
`wait_for_events` in the workflow tests' common module waited on a condvar with no deadline. When an awaited event never came (the machine_load clock-back test, #1082), the test hung until the CI job's own timeout and printed nothing useful. It now waits at most `EVENT_WAIT` (60s) and panics listing every recorded event type and outcome.

## What we learned
A hung test hides its cause; a bounded wait that prints what did arrive found the machine_load race in one run (`held` then `released`, never `waited_out`).

## Keep doing
Every test wait has a deadline, and its failure message names what it saw instead of what it wanted.
