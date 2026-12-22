---
schema: 1
kind: pr
pr: 1059
title: Disable git gc and auto maintenance in commit_guard test fixture
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Fixed an intermittent CI flake (`cp: cannot stat '.../.git/objects/maintenance.lock'`, hit on PR #965) in `crates/tamma-git/tests/commit_guard.rs`:
- Set `gc.auto = 0` and `maintenance.auto = false` in `commit_guard::init()` so background `git maintenance run --auto` never races with `a_redirected_git_folder_fails_the_guard` (`cp -R .git .fakegit`).
- Explicitly set `maintenance.auto = true` alongside `gc.auto = 1` inside `a_commit_never_starts_automatic_maintenance_or_its_hook` so that test still verifies `repo_guard::SAFE_OPTIONS` blocks automatic maintenance.

## What we learned
- `crates/tamma-workflows/tests/common/mod.rs` already disabled `maintenance.auto`, but `crates/tamma-git/tests/commit_guard.rs::init()` did not, allowing detached maintenance after `Fx::new()`'s initial commit to race with tests that copy `.git`.
