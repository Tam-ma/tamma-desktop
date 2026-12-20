---
schema: 1
kind: pr
pr: 892
title: Add canonical model identity and variant selection (D13-1)
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Story D13-1 of the model-first routing epic (#855) adds canonical_model:
one identity (vendor, family, version, slug) for the same model across
drivers. It drops router prefixes, date, effort and context suffixes,
gives local endpoints a local: namespace and keeps unknown vendors in
their own namespace. Variant selection logs every effort fallback.

## What we learned

Two review rounds found real identity bugs. Unknown vendors had been
merged, so acme/foo and other/foo collided. Date and effort suffixes
appear in either order and must give one slug. A router's vendor prefix
has to match the model table row, or acme/opus would become the vendor
model. Ties need a fixed order (undated, no context tag, newest date,
original order), and a plain alias beats a long-context full id. The only
round-2 blocker was rustfmt.
