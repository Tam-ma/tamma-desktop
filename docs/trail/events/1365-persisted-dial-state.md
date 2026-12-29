---
schema: 1
kind: pr
pr: 1365
title: Persist lowered autonomy dial state for open runs
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added the `run_dial_floors` table in `crates/tamma-workflows/src/db.rs` (created on database open without bumping `SCHEMA_VERSION`), updated `store_policy` in `crates/tamma-workflows/src/policy.rs` to atomically record lowered dial values for all currently open workflows, dev runs, and requirements runs (and update/clear them when the dial is raised), exposed `Workflows::lowered_dial_for`, and wired `WorkflowsPreStartGate` in `crates/tammad/src/daemon.rs` to combine in-memory and persisted lowered dial values. Added unit tests covering lowering between turns, reopening across restarts, partial raises, and clearing on raise.
