---
schema: 1
kind: pr
pr: 1322
title: Require private run scratch directory for step-result files and declare private_run_scratch
date: 2026-12-26
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `Workflows::try_run_scratch_dir` returning the underlying OS error when the run's private scratch folder cannot be created, removed the `cwd` fallback in `crates/tammad/src/brain_exec.rs` when materializing step-result envelopes (failing the step with `local_detail` naming the OS reason while preserving the AI's raw reply in the run's local outputs whenever possible), and declared `CAPABILITY_PRIVATE_RUN_SCRATCH` (`private_run_scratch`) in `tamma-brain-client` (with tests verifying capability length <= 32 and total count <= 64).

## What we learned
- `CallOutcome.note` is scrubbed to a closed wire code (`step.failed`) for Brain receipts, so human-readable diagnostics belong in `CallOutcome.local_detail` (never sent over the wire).
- `keep_cloud_output` persists under `receipts` with `KEEP_PREFIX` + `cloud.steps`, keeping the AI's raw reply in the run even when private scratch directory creation fails.
