---
schema: 1
kind: decision
title: Coding and debugging runs on Tamma AI follow the server's own steps
date: 2026-12-26
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
Coding, debugging and issue runs on Tamma AI stopped early, because Desktop expected other step names
and reports than the server uses. Desktop now does the steps the server names, sends a complete report
for each, and shows its questions with only the choices it offers. A debugging run can go back to
coding without a confirmed cause, with the person's words. The Orchestrator answers a question of
Tamma AI only where the person's automation level covers that choice; all other questions are the
person's. A review's decision also counts when the reviewer quotes program code before it.

## What we learned
- Made-up step names in the test server let all tests pass while real runs stopped at the first step.
- `crates/tamma-brain-client/contracts/server-steps.v1.json` holds the steps, the reports they need and
  their choices. The test server reads it, so a step, a report or a question that is not in it fails a test.
- An automatic answer that is not taken goes to the person, and is not sent again.

## Keep doing
- Change the contract file first when a step changes, then the code.
- Run every flow once to its end against the real server before a release.
