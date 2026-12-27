---
schema: 1
kind: pr
pr: 1323
title: Enforce local-merge rules for the starting branch (git.merge.base level 100)
date: 2026-12-26
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added the dedicated `git.merge.base` action (`level = 100`, `min_level = 100`, alias `effect:git.merge.base`) to `action-matrix-v2.toml` and `governance_labels.rs`, added fail-closed `Forge::try_has_remote`, hardened `WorkflowForge::perform` so repositories with any remote (or unknown remote state) never merge into the starting branch, and updated `engine.rs` (`cloud_deliver_effects` and `run_effect_for`) to durably refuse local merges after any push/PR/merge refusal or opened PR across restarts and sub-runs while returning `DeliveredLocalMerge` when an earlier no-remote step already merged the same head.

## What we learned
- `tasks` stores task status in column `state` (not `status`); fail-closed `.unwrap_or(true)` on a bad column name turned `has_delivery_refusal` permanently true until integration tests caught it immediately.
- `WorkflowForge` tests that exercised local merges previously reused `setup_pr_mode()` (which configures an `origin` remote); switching those two tests to `setup_forge_fixture(false)` aligned them with the no-remote rule.
