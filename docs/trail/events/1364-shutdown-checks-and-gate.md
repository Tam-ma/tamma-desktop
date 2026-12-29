---
schema: 1
kind: pr
pr: 1364
title: Guard cancellable checks on shutdown and block lowered/over-limit turns
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Guarded cancellable check call sites (`devrun_verify_gate_step` test/lint/build in `crates/tamma-workflows/src/devruns/driver.rs`, `prove_exact` and `standalone_completion` in `crates/tamma-workflows/src/completion.rs`) with `self.unless_shutting_down()?` before judging or saving outcomes so daemon shutdown never records a failed check or caches `NotProven` proofs. Mapped `spend_over_limit` and `level_lowered` pre-start denials to `CallOutcome::blocked("governance.denied")` (and `workflow_cancelled` to `CallOutcome::blocked("cancelled")`) in `crates/tammad/src/brain_exec.rs`, and enforced lowered autonomy levels inside `PreStartGate` (`hub.rs`, `pre_start.rs`, `daemon.rs`) so retrying a writing turn after lowering the dial is refused until the level is raised.

## What we learned
Because `workflow_cancel_poll` returns true on daemon shutdown as well as workflow cancellation, every caller of `run_cancellable_with` must check `unless_shutting_down()` before interpreting a non-zero exit or timeout as a real check failure.
