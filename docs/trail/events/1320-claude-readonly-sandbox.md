---
schema: 1
kind: pr
pr: 1320
title: Add read-only run-root mode to tamma-sandbox for reading steps
date: 2026-12-26
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `PolicyBuilder::read_only_run_root()` to `tamma-sandbox` (honored by the macOS Seatbelt and Linux bubblewrap backends, failing closed on backends that do not declare support), exposed `CommandSandbox::build_read_only_turn_policy` and `LauncherConfig.read_only_run_root` in `tamma-providers`, and wired `hub.rs` to use the read-only policy and disable `local_server` when `sandbox_read_only` or a strictly read-only `allowed_tools` list is active.

## What we learned
- `LauncherConfig.read_only_run_root` uses `#[serde(default, skip_serializing_if = "std::ops::Not::not")]` so existing launcher configs and the test-platform kit contract stay byte-identical when `false`.
- `sandbox_profile` now reports `writes: ["scratch folder"]` instead of `["run folder", "scratch folder"]` whenever `policy.is_read_only_run_root()` is true.
