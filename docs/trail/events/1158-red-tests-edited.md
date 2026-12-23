---
schema: 1
kind: pr
pr: 1158
title: A flow step that changes nothing cannot keep a refused test edit
date: 2026-12-23
session: a690b940-3d5e-4db3-bda7-8d9219bbb9e0
agent: claude-code
---

## What happened
Fixes #1153 for 0.1.71, stacked on #1135.
- On the flow path, a refused `existing_tests_edited` edit stayed in the worktree.
- The floors ran only on a turn that changed the worktree, so a retry that changed nothing passed, and the run completed with the weakened test.
- Now:
  - every editing turn runs the existing-test guard against the pre-run baseline;
  - a refused edit is put back, as the native path already did;
  - `verify_gate` runs the same guard before it reuses a cached pass.

## What we learned
- A floor that runs only when the worktree changed misses what an earlier step left behind. A refusal that doesn't put the change back must be checked again on the next turn.
- The native and flow paths had different floors for the same rule. When one path gets a guard, check the other.
- The flow path has no way to approve an edit to an existing test. That approval belongs in the flow (#1149's `refusal_routes`), not in code.

## Open
- A no-change retry after `new_tests_pass_on_base` still passes the floors. The new tests stay, and verify doesn't run them on the base.
