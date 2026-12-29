---
schema: 1
kind: pr
pr: 1360
title: Improve turn cancellation, process-tree cleanup, and stop controls
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `ManagedChild` process-tree tracking (`crates/tamma-providers/src/process_tree.rs`) using Unix process groups with high-precision identity-verified detached-descendant cleanup and Windows `CREATE_SUSPENDED` + anonymous Job Objects without `KILL_ON_JOB_CLOSE`. Wired stop/cancel controls for standalone requirements, remote thread interrupts (inside `Threads::interrupt` after validation/deduplication and before replacement kicks), cancellable completion/devrun checks, and Desktop stop buttons with per-turn streaming cursors. Added cross-platform `process_tree_stop` integration tests.

## What we learned
Graceful protocol interrupts on persistent RPC peers (`codex app-server` / ACP) must clean up surviving descendants without retiring a clean pooled peer, and `cargo-nextest` requires `harness = false` binaries to handle `--list` or test discovery exits 104.
