---
schema: 1
kind: pr
pr: 1326
title: Ask on the computer only before each unconfined project check on Windows
date: 2026-12-27
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `Workflows::authorize_cloud_action_computer_only` (`ALWAYS_HUMAN`, `force_human = true`, `computer_only = true` in the bookmark subject) and enforced `computer_only` in `crates/tamma-workflows/src/tasks.rs` (rejecting paired phones with `APPROVAL_COMPUTER_ONLY` and non-person principals with `OVERRIDE_PERSON_ONLY`). Wired Windows unconfined project check runners (`crates/tammad/src/brain_exec.rs`, `crates/tamma-workflows/src/completion.rs`, and `crates/tamma-workflows/src/devruns/driver.rs`) to ask on the computer only before each check command, stating plainly that the check is not locked to the project copy on Windows. Added `crates/tamma-workflows/tests/computer_only_checks.rs`.
