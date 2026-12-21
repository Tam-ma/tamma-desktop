---
schema: 1
kind: pr
pr: 1022
title: A held write to a secret file is refused, with or without a managed worktree
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
A step's call outside its allowed tools that wrote a secret file (`Write` or `Edit` of `.env`)
on a writing step with no managed worktree was put to a person as "Edit a file outside a
managed worktree?" instead of being refused (#1021). The branch meant to skip secrets compared
the action to `fs.write.secrets`, which the catalog doesn't have: a write to `.env` is
`fs.read.secrets`. Its other guard looked only at the call's additional entries, and the secret
was the primary one. The held path now checks every entry for a secret file, the same test its
refusal message uses. Introduced with #860.

## What we learned
- Match an action id only against the catalog. A comparison to an id that doesn't exist reads
  like a guard and protects nothing.
- A guard that checks only `additional` entries misses a primary entry. Check all entries.

## Keep doing
Cover each branch of a held-call decision (with and without a worktree, each write tool and the
shell) with the same assertion, so a branch that skips a floor shows up as one failing case.
