---
schema: 1
kind: pr
pr: 888
title: Resolve an account's default model before model-group quota checks
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

A chain entry with a blank model passed Some("") to the quota checks. A
blank model fails closed across every model group, so an exhausted
sibling group (agy:3p-weekly) excluded an account whose default model sat
in a healthy group (agy:gemini-weekly). The blocks and model_unavailable
checks also missed restrictions on the real default. The fix resolves the
model first: requested, then default_model, then config.model, then none.
No resolvable model still fails closed. The lib suite ran 1099 tests.

## What we learned

Resolving the model for quota checks was not enough. The review showed
the same blank entry had to resolve everywhere else: the ModelUnavailable
cooldown was recorded and read under different keys, the launched CLI
model could differ from the one used for routing, and blank switch targets
did not match. Any value used to decide must also be the value launched.
Normalize blank strings to None at each comparison, not only at the caller.
