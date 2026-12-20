---
schema: 1
kind: pr
pr: 795
title: Tell the coder up front not to nest acceptance tests as subtests
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

In gridcalc fix7 the coder wrote one acceptance test with its cases as
`t.test` subtests. The red check named 10 of the 11 failing tests, refused
with `unnamed`, and sent the coder back for a 49 s turn only to flatten it.
The rule existed only in the refusal message, never in the first brief.

## What we learned

Node counts the parent of failing `t.test` children as a failure itself but
prints it like a group. Reproduced on node 25: a test holding two failing
children reports `fail 4`, while only 3 names are leaf failures. So the count
never matches the names. `describe` groups stay allowed because node does not
count a suite as a failing test. When a refusal teaches a rule, put the rule
in the brief that comes before the refusal.
