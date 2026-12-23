---
schema: 1
kind: pr
pr: 1083
title: Engine 13 stage prompts from the R2 store, step results, filed issues, reads_stages send-back
date: 2026-12-22
session: 4f6796bc-2ac4-483f-9fdc-0b1992b54eb5
agent: claude-opus-5-5
---

## What happened
- Role prompts now come only from the signed R2 store or Brain `stage_prompts`. The vendored copy and its sync script are gone, and CI fails if they come back.
- Each step saves a JSON result: issue-cycle in `cloud.steps`, devruns as documents or a `step_results` fallback in facts. App-run VerifyGate and `file_issue` save theirs too.
- Filed issues appear in run results: `outputs.cloud_runs[run].filed_issues` for issue-cycle, `summary.filed_issues` for devruns.
- A step sent back by a review or a failed check gets the named stages' newest results (`reads_stages`). This works in local coding and debug, Brain devruns and the issue cycle. An editing step whose named stage has no result stops before it runs.

## What we learned
- With no built-in prompts, any test that reaches a stage mapped to a role prompt needs a seeded store or user layer. The tammad e2e home has `seed_role_prompts()`.
- Main's cached test runs (`cached_test_run`) let refactor and verify reuse green's run when the code is unchanged. A test that wants verify's own run to fail has verify write a file.
- A devrun's `reads_stages` only reads its own run's stages, not the parent issue-cycle's.

## Keep doing
- Prove each send-back test against a mutation that disables the reads, then restore it.
