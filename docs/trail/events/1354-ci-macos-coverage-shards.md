---
schema: 1
kind: pr
pr: 1354
title: Shard macOS coverage tests in parallel and fix three timing-sensitive tests
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Split the macOS CI coverage run in `.github/workflows/ci-and-security.yml` into a build-once nextest archive job, 4 parallel macOS test shards, and a merge/report job. Fixed three timing-sensitive test failures (`a_page_that_never_finishes_loading_does_not_stall_later_clicks`, `b6_every_supported_matrix_action_is_actually_allowed_at_high_dial`, and `settled_refusal_wins_after_automation_level_raised`).

## What we learned
- The `ci` nextest profile included a Windows-only DLL requirement with `on-missing = "error"`, so macOS archive creation needed a dedicated profile.
- `llvm-cov` requires the extracted instrumented binaries alongside the merged `.profraw` profiles, and corrupt profiles must be pruned on each shard before artifact upload while keeping the aggregate corruption threshold.
