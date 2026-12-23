---
schema: 1
kind: pr
pr: 1158
title: A flow step that changes nothing cannot keep a refused test edit
date: 2026-12-23
session: a690b940-3d5e-4db3-bda7-8d9219bbb9e0
agent: claude-code
---

## What happened
Fixes #1153 for 0.1.71, stacked on #1135.
- On the flow path, a refused `existing_tests_edited` edit stayed in the worktree.
- The floors ran only on a turn that changed the worktree, so a retry that changed nothing passed, and the run completed with the weakened test.
- Now:
  - every editing turn runs the existing-test guard against the pre-run baseline;
  - a refused edit is put back, as the native path already did;
  - `verify_gate` runs the same guard before it reuses a cached pass.
- The same hole held for `new_tests_pass_on_base`: a retry that changed nothing passed, and verify never ran the new tests on the base.
  - Now `verify_gate` also runs the tests the run added since it started on the base, before the cache.
  - The flow completes only after verify passes, so new tests that pass on the base can no longer reach done.
- Without a route for the refusal, an agent that edits an existing test every turn ends at a question to the person:
  - `max_rounds` when the flow routes `needs_revision` back by name;
  - `flow_escalated` once the stage's attempts are spent.

- The proof run (the tests alone, before the fixes) showed a worse bug: the flow path never recorded the pre-run baseline (`dirty_before` and the snapshot of files already changed).
  - The existing-test guard compared with the commit, so the person's own uncommitted change to a test read as the run's edit, and this PR's restore overwrote it.
  - Flow runs now record the base commit, the changed files and their snapshot once, before the first model turn or verify, as the native path does before red.
  - With no base commit, an editing step's floors and verify fail closed, as #1135 rules. HEAD is no stand-in.

- A flow run already past its first step when Tamma is upgraded has no recorded baseline. If any test differs from the base, it stops at a card (`unrecorded_test_changes`) that lists the files: keep them as the person's, or restore them. If nothing differs, it records the baseline silently. This is the supervisor's ruling: never adopt a possible earlier edit as the person's (false done).

## What we learned
- A floor that runs only when the worktree changed misses what an earlier step left behind. A refusal that doesn't put the change back must be checked again on the next turn.
- The native and flow paths had different floors for the same rule. When one path gets a guard, check the other.
- The flow path has no way to approve an edit to an existing test. That approval belongs in the flow (#1149's `refusal_routes`), not in code.

- Before adding a step that writes files back, check where its baseline comes from on every path. A restore built on a missing baseline erases the person's work.
- Every refusal code needs the same check: does a no-change retry clear it, and does verify measure it again?

## Open
- "Already had a step" is `step_seq > 1`. A new run whose first step was blocked before it recorded (a missing stage input) asks at its next step when the person had test changes before the run. That is a needless question, not a false done.
- Verify's new-test proof runs a base checkout on every verify that has new tests, cache hit or not. It could be cached by worktree fingerprint later.
