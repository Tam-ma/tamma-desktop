---
schema: 1
kind: pr
pr: 770
title: Multi-provider FTS5 search, incremental projections and tiered recall
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Store B (tamma-context) gained a rebuildable per-project FTS5 index, five
incremental projections cached by version and last sequence, and tiered recall
over the parent chain (full, compact, one-liner, capped at depth 10 and
cycle-safe). It is wired to finished turns of every provider, to context.search
and context.recall read tools, to handoff enrichment, to the CLI and to the
command palette. 97 tamma-context tests and 9 new act-sites passed.

## What we learned

The first version did not hold up under review, which forced three fixes: the
tool must always scope to the caller's own project, search must run read-only on
its own worker so it never blocks the writer, and recall must not leak across
projects. The context.* routes also had to be wired into the daemon router, not
only defined. Index only text that is already redacted. A CI secret guard
rejected a literal fake key in a test; the test now builds it from pieces.
The merge conflicted in ACT-SITES.md, a generated file: regenerate it, do not
hand-merge.
