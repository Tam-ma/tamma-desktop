---
schema: 1
kind: pr
pr: 1324
title: Prevent thread_merge_back from advancing non-Tamma user branches
date: 2026-12-27
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Updated `Workspace::merge_back` in `crates/tamma-git/src/worktrees.rs` so automatic merging only runs when the target checkout is a Tamma-managed parent worktree still on the branch Tamma created for it. When the parent checkout is the user's own repository checkout (or its branch is not proven to be Tamma's branch for that thread tree), `merge_back` still runs hygiene checks and commits the child's work onto the child's own `tamma/...` branch, but never calls `land_local` to advance the user's branch (even when that branch, such as `main`, is not currently checked out) and returns `Landing::ReadyToMerge`. Added a regression test in `crates/tamma-threads/tests/tree.rs` verifying unchecked-out `main` and the active branch stay untouched.
