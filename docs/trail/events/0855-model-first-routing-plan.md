---
schema: 1
kind: pr
pr: 855
title: Spec, architecture and Epic D13 plan for model-first routing
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

A docs-only PR: spec, architecture and Epic D13 (seven stories, discovery
first) to replace flat per-role account/model chains with a role model order,
a native account order and a third-party provider order. Several owner
decisions were recorded from the Lawh page, and a few features were dropped
as over-built (legacy entry overrides and the empty-model placeholder, and
the Jev sizing change).

## What we learned

Five review rounds each found design gaps against the real code, not the
doc: failover must stay on the same canonical model before moving on;
metadata such as canonical model and effort belongs on the chain entry, not
in parallel position-indexed vectors that reordering misaligns; policies must
be keyed by routing role, not work role; and fresh installs must start with
the migrated flag set or the first reopen migrates generated chains. Exact-ID
matching must come before canonical grouping so near-identical model names
stay distinct. Read file and line references in a design against the code
before trusting them.
