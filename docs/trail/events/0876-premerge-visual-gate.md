---
schema: 1
kind: pr
pr: 876
title: Block unaccepted screen-check findings before merge and scrutinise UI flows
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

The u41h defect passed completion because the pre-merge check list did not
include the blocking screen-check (visual verify) findings; they were only
tested after merge. The pre-merge check now adds that gate, and the completion
and pre-merge prompts tell the checker to read frontend handlers (option
values, dependent-control resets, request-to-reload wiring) and not to trust
static page tests.

## What we learned

Diff review already sends unaccepted blocking visual findings back to
implement, so the new gate is only a backstop, mainly for the Tamma AI
delivery path; the prompt change is the real fix. Review pushed back on
wording that failed any UI item nobody had exercised: an item is marked not
done only when a concrete defect is found, and a test now keeps the gate quiet
for skipped, accepted and warning-only results. The new premerge test failed on
the CI runner because no global git author was set; tests that commit must set
an explicit identity.
