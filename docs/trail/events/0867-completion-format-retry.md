---
schema: 1
kind: pr
pr: 867
title: State source count and retry ask_completed format mismatch once
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

In u41f the pre-merge ask sent 36 `Asked item` sources and the model collapsed
them into one inner list. Failing closed on that single structural slip
escalated to the person, who requested a revision, and a 7-minute rework round
(implement #3) followed. The prompts now state the exact `sources` length, and
one format-correction retry runs for structural errors only.

## What we learned

A retry must never be able to erase a genuine `done: false`. Review found that
the raw reply must be scanned for a negative item even when parsing fails, and
a second commit covered replies with object-keyed groups (`{"0": [...]}`),
where an all-true retry could have hidden one. Where a negative finding is
identifiable, fail closed with it and do not retry. The retry emits
WORKFLOW.COMPLETION.FORMAT_RETRIED without raw model output and is covered in
event_contract.
