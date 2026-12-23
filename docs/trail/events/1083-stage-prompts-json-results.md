---
schema: 1
kind: pr
pr: 1083
title: Stage prompts from the store, a JSON result for every step, filed issues, reads_stages send-back
date: 2026-12-23
session: 4f6796bc-2ac4-483f-9fdc-0b1992b54eb5
agent: claude
---

## What happened
Release 0.1.70, item (d).
- Role prompts now come only from the signed store or the Brain's `stage_prompts`; nothing is vendored in the repository.
- Every step saves a JSON result, and filed issues are listed once each in the run result.
- A step that is sent back reads the newest saved result of each stage it names (`reads_stages`).

Two review rounds found these problems, and each fix has a test that fails on the old code:
- A kept result could carry an earlier step's notes and check output. It now keeps the receipt, the reply, and only the notes, checks and lint output this step changed, each bounded.
- "Newest result" was chosen by step number, so a fresh pass after a restart lost to an older one. It is now chosen by save order (`docs_saved`).
- An editing step with a missing read stalled the run. It now reports itself blocked (`WORKFLOW.STAGE_OUTPUT.MISSING`), so the flow's own route decides what happens next.
- The request, notes, check output, changed-file list and diff reached the prompt as plain text. They are now fenced as data.

## What we learned
- A run-wide field such as `facts.notes` or `last_test_output` is not a step's own output. To keep "what this step did", compare against the facts the step started with.
- Order by when things were saved, not by a counter that a restart resets.
- A merge from main can add new struct literals that miss a field this PR adds. CI's compile catches it before any test runs.

## Keep doing
- Break each review fix on purpose and confirm a test fails.
- Read the fix diff yourself for the property the reviewer asked about.
