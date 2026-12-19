---
schema: 1
kind: pr
pr: 891
title: Split verified_done suites to stay under the Windows test timeout
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Redid #858 (closed) on current main. Large multi-case tests in
verified_done.rs now run at most 4 workflow runs each, as 78 focused
tests sharing assertion helpers, so nextest runs them in parallel. All
probes and assertions are kept. The file takes 77.4 s locally.

## What we learned

The cause was test size, not a slow check. Each run builds a real git
repo, SQLite state and a worktree: about 3.5 s on macOS and 10 to 12 s on
Windows CI, so 24 to 26 runs in one test passed the 240 s per-test limit
only there. Splitting beats raising the timeout, because the limit then
measures one case. When a closed PR is redone, branch from current main
and check that no assertions were lost.
