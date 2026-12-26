---
schema: 1
kind: pr
pr: 1311
title: Coding and debugging runs on Tamma AI follow the server's own steps
date: 2026-12-26
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Merged PR #1311 (`80a798038` -> `a63380a15`). Coding, debugging, and issue runs on Tamma AI now follow the server's steps (`crates/tamma-brain-client/contracts/server-steps.v1.json`, pinned in `Tam-ma/tamma#936`), declare `settle_choices` on `desktop-coding`, `desktop-debug`, `desktop-issue-cycle`, `desktop-subtask`, and `x-tamma-client-capabilities`, support every choice on `review_settle_person` and stuck-review cards plus Stop while waiting, extract closing review JSON verdicts when preceding prose quotes code with braces (both local and Tamma AI), and hide/refuse `desktop-triage` until issue selection is wired.

## What we learned
- Recognising review-settlement questions by offered choices (`asks_about_review`) must include `accept` so `revise` notes reach the next coding prompt without leaving this computer.
- Checking `not_startable_here` must run on the resolved `workflow_id` (including requirements handoffs), not only the initial `playbook`.
- Built-app verification against a local server driven by `server-steps.v1.json` (20/20 cases across coding and debug) complements live-server runs when rare escalation states cannot be triggered on demand.

## Keep doing
- Update `server-steps.v1.json` first and pin server tests against the exact commit SHA before merging.
- Verify `active_runs: 0` and revoke throwaway test seats cleanly at the end of every release check.
