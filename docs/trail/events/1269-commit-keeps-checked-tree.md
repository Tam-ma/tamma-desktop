---
schema: 1
kind: pr
pr: 1269
title: A commit of exactly what was checked and approved keeps both
date: 2026-12-25
session: f53bb4c8-0ed9-4349-aec2-1cfdf65c493b
agent: claude-code
---

## What happened
A commit step cleared the checks and the approval whatever it recorded, so every push after it asked again. Both now stand when the commit has exactly the tree that passed the checks and was then approved, and its one parent is the commit both were read on. Anything else clears them as before.

## What we learned
- The same files are not enough: a merge can leave the tree as it was and still bring in another history. So the parent is compared too.
- What was approved is read from the checkout after the review and compared with the tree the checks saw. A file that changed during the review therefore keeps nothing.

## Keep doing
- Keep an approval only for content that is proven the same. When it cannot be read, ask again.

## Open
- What was approved is kept in memory only, so a push after a restart asks again.
