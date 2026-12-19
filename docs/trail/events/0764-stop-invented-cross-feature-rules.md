---
schema: 1
kind: pr
pr: 764
title: Stop requirements and answers from inventing cross-feature restrictions
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

In a multi-part requirements run, ASSESS invented an ambiguity ("does the
booking quota also apply to legacy CSV import?") although the import section
already listed its own rejection rules. The Orchestrator's workflow.answer then
settled it as "reject over-quota legacy rows", which overrode the request and
broke legacy import. The fix is two prompt sentences (policy::ASSESS and the
asks hold prompt) plus one prompt-text unit test.

## What we learned

The damage came from two stages compounding: a manufactured question gave the
answerer something to decide, and the answerer then narrowed an explicit rule.
Both prompts need the guard, because fixing only ASSESS leaves the answerer free
to invent restrictions on any real gap. The test only pins the prompt wording;
the run-time effect was not measured in a new benchmark run.
