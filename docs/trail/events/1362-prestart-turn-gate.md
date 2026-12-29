---
schema: 1
kind: pr
pr: 1362
title: Add central pre-start gate before every provider turn attempt
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `PreStartGate` (`crates/tamma-providers/src/pre_start.rs`) evaluated inside `ProviderHub::run_turn_inner` before every provider turn attempt (initial start, retry, failover, resume, chat, queue, and workflow turns), sampling pre-hold `spend_over_limit` for metered API accounts (exempting subscription and local accounts) and wiring live workflow-cancellation checks from `Workflows::is_workflow_cancelled`. Added `pre_start_gate` integration tests including a source-level ratchet verifying no production crate invokes `ProviderDriver::run_turn` or `run_turn_streaming` outside `hub.rs`.

## What we learned
Sampling `spend_over_limit` after `cost.reserve` makes an attempt count its own reservation; sampling before reserving avoids false self-denial at the exact limit boundary.
