---
schema: 1
kind: pr
pr: 1085
title: A merge is done only when it merged
date: 2026-12-23
session: 4f6796bc-2ac4-483f-9fdc-0b1992b54eb5
agent: claude
---

## What happened
A Brain `merge` step whose local landing was blocked (for example, the person's checkout had uncommitted changes) returned `Delivered`. The Brain got a plain `done`, and the issue cycle (`merge` → `pass` → `delivered`) ended as delivered while main was unchanged.

`cloud_deliver_effects` now counts a merge effect only when `merged == true`. A blocked local landing returns `MergeBlocked`: the step fails with `git_action.failed`, and the person is told in chat which branch holds the work and why. The contract has no "branch ready" outcome for `merge`; the supervisor ruled that a failure is the honest report.

In the forge connector, `merge_one` now refuses three cases:
- a provider reply with `merged: false` (NOT_MERGEABLE);
- an already-merged pull request whose merged head isn't the reviewed one (HEAD_MISMATCH);
- a kept receipt from an earlier version that recorded `merged: false`.

Lost-reply reconciliation no longer settles a merge of another head. Gitea no longer keeps an open pull request's trial-merge SHA as its merge SHA.

## What we learned
- Every "done" for a merge must come from the forge's or the local merge's own `merged == true`, never from a SHA or a 200. Open pull requests carry a trial `merge_commit_sha`; SaaS closed issues and deleted branches on that (tamma#832).
- The Lite end-to-end path ends at `open_pull_request` once it reports `local_branch_ready`, so a `merge` step there never runs. To reach the merge step, test it on push → merge.
- A failed step's receipt carries no `action_key`. Find it by its position after the step before it.
- Assert messages that print connector errors or responses trip CodeQL's cleartext-logging alert. Assert on codes and fields instead.

## Keep doing
- Write a failing test through the real daemon for every false "done", and check by mutation that each new guard has a test that fails without it.
- When a fix lands, read every consumer of the same signal (`merged`, `merge_sha`) for the same mistake.
