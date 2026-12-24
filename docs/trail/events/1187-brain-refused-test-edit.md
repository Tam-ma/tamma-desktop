---
schema: 1
kind: pr
pr: 1187
title: Tamma AI runs measure test edits from the recorded base, never HEAD
date: 2026-12-24
session: 94c44a17-d3f8-4338-a853-b39d86496a64
agent: claude-code
---

## What happened
Fixes #1176 for 0.1.72, stacked on #1158.
- On a Tamma AI run, Desktop refused a weakened test but left it in the worktree. The next steps committed it and verify passed on it.
- The guard's base was `HEAD`. An agent that weakened a test and committed it in the same turn was never refused at all.
- The tests alone, before the fix, showed 5 failures and a passing control.
- Now `Workspace::effective_base` gives the base: the newest base commit a Desktop sync recorded that `HEAD` still holds, else the commit the worktree was made from. It is in the worktree registry, so a restart keeps it.
- The run's existing tests are compared with it after every writing turn, before verify's checks, and before a commit. The commit records exactly the tree that was compared.
- A refused file is put back after the worktree was kept as a pinned checkpoint.
- The refusal's old note, `existing_tests.edited`, was not in the closed list of receipt reasons, so the server only ever read `step.failed`. It is now `existing_tests_edited`, the server's own spelling.

## What we learned
- The server's `commit` does not move the worktree's `HEAD`; only `sync` and an agent's own `git commit` do. A guard based on `HEAD` can look right until one of those runs.
- Compare what a commit would record as well as the files on disk. A test taken out of the index and ignored is still on disk, so the checks pass, and it is missing from the commit.
- Record a synced base before the merge, not after. A stop between the two then leaves a base nobody uses, instead of upstream test changes read as the run's own edits.
- A new receipt code must be added to `receipt_reason` in tamma-brain-client, or it reaches the server as `step.failed`.
- Failure injection that fires on every registry write tests a different moment once a write is added in front. Aim it at the write it means.
- `cargo nextest run --lib` applies to every `-p` package: integration tests in `tests/` are silently left out.

## Open
- #1177: local coding runs still miss a weakened test that is already committed. `effective_base` is public for that fix.
- `Workspace::guarded_git` is refused when a guarded git setting changed since the worktree was made (husky's first install sets `core.hooksPath`), or `info/grafts` is not empty. The guard then compares by object reads only (`Workspace::comparison_git`): clean turns and verify go on, a refused edit is left for the agent to undo, and commit still fails until the setting is put back. A worktree that cannot be read at all is blocked with `git_action.failed`; `no_base_commit` means the base is missing.
- A kept `verified` state from a version without this guard would be delivered unguarded, so this goes to main before #1094.
- An agent's own commit of a weakened test stays in the branch history under the delivered commit.
- A `.rs` file with product code beside its tests is refused and not put back.
