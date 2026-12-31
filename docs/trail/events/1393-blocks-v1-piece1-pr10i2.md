---
schema: 1
kind: pr
pr: 1393
title: Unified tool request validation, canonical path containment, shared review-reads pre-start, and failure/save-error handling for blocks.v1
date: 2026-12-31
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added unified tool request validation (`parse_strict_argv` + `validate_blocks_v1_tool_request`), canonical path containment inside the run folder, shared pre-start review-reads resolution (`resolve_review_subject_step_names` + `pre_start_input_with_reads`), and normalized failure/save-error handling (`failed`, `cannot`, unrouted `blocked`, rejecting AI-emitted `not_allowed`, and converting commit/save errors into a persisted `failed_step` card) for `blocks.v1` piece 1 while keeping `SUPPORTED_BLOCKS_V1_PIECE = 0`. Added integration and unit tests in `crates/tammad/tests/blocks_v1_pr10i2.rs`.

## What we learned
- Computing reviewed prior steps once in `BlockDriver::resolve_review_subject_step_names` (excluding earlier checks when `reads` is omitted) and passing the same resolved list to both `pre_start_input_with_reads` and Phase 2 execution keeps pre-start account selection and execution-time reviewer independence aligned on flows that omit `reads`.
- Turning any commit/save error during Phase 3 into a persisted `failed_step` card with the cleaned explanation ensures the open-card waiting gate prevents caretaker sweeps from restarting the AI on an unsaveable result.

## Keep doing
- Route every `blocks.v1` tool request through `validate_blocks_v1_tool_request` with strict argv parsing, per-subcommand flag allowlists, canonical path resolution inside `run_folder`, and outbound private-value checks on search strings.
