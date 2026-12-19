---
schema: 1
kind: pr
pr: 893
title: Add the right-pane Overview tab and hide Diff / PR by default
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Right-pane half of D15-26 (the status-answer story in the D15 catalog,
#857). Overview is the default tab with status, tasks by user, an
epic and story tree and a subway-style queue map. Diff / PR sits behind
a Settings toggle, off by default. It works without a Tamma account and
updates from the event store. Final tests: 372 files, 2,983 tests.

## What we learned

Review kept finding places where the tree, the status list and the map
disagreed about the same run. A run's own state must beat its stages, and
runs with equal update times need one tiebreak everywhere (the workflow id).
The document preview read nothing because document_get answers with
{ envelope: { body } }, so it always showed the fallback. Late fetches need
a sequence number so an old answer cannot replace a newer one. Check
whole-window screenshots in Arabic: mixed-direction titles need bdi, and
labels from the catalog keep narrow tabs from clipping.
