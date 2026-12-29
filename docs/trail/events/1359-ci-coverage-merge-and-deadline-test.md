---
schema: 1
kind: pr
pr: 1359
title: Skip redundant macOS coverage prune pass and fix HTTP deadline test jitter
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Removed the redundant second `prune-profraw` pass in the macOS coverage merge job in `.github/workflows/ci-and-security.yml` (each shard already validates and prunes its own profiles before upload) while preserving the aggregate shard quarantine budget, and fixed `http_api_tool_loop_enforces_single_total_deadline_across_rounds` in `crates/tamma-providers/tests/allowlist_enforcement.rs` to assert against the actual round start timestamps and terminal interval rather than wall-clock assumptions.

## What we learned
Re-running `llvm-profdata` over 6,000+ already-validated profiles in the merge job pushed the report job past its timeout; measuring only inter-arrival gaps in a multi-round deadline test misses a slow terminal round unless `t_end - arrivals.last()` is checked too.
