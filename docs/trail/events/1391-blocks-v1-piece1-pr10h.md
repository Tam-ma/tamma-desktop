---
schema: 1
kind: pr
pr: 1391
title: blocks.v1 piece 1 PR 10h — step tool approvals, reviewer independence, local metadata, and stand-in AI harness
date: 2026-12-31
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added step-scoped tool approvals, project-scoped local-read grant persistence, reviewer independence, honest `look`/`record`/`partly` handling, automatic `tamma_secrets::guard` scrubbing, local-only run folder metadata, real CLI binary version + contract trial verification, and an executable stand-in AI end-to-end test harness for `blocks.v1` piece 1 while keeping `SUPPORTED_BLOCKS_V1_PIECE = 0`:
- Added `ResolvedBlocksV1Tools` and `BlocksV1StepApprovalHandler` in `crates/tammad/src/blocks_v1_executor.rs` covering `read`, `grep`, `glob`, `git_read`, `tracker_read`, `forge_read`, `edit`/`write`, and `web`, enforcing read-only check steps, blocking secret file targets, and refusing unrecognized tool names before launch.
- Persisted `(project_id, program, program_version)` on `before_ai_start` cards so `"Always in this project"` writes `blocks_v1_local_read_grants` atomically; added `blocks_v1_program_trials` and CLI `--version` probing without `"default"` project fallbacks.
- Added `[reply_format]` with declared `options` and `partly` words to `assemble_full_step_brief`, and mapped `partly` replies to `AiStepReply::OnlyAPart`.
- Excluded prior step authors on both `check` and `work: "review"` stages via read-only SQLite lookups (`list_step_authors_readonly`), refused unbuilt `look` stages without `cannot_tell` before running, and saved full `record` content.
- Added automatic `tamma_secrets::guard::scrub` inside `blocks_v1::safety::scan_and_clean`, and stored `(project_id, run_folder)` in local-only `blocks_v1_run_local_meta` while stripping local path keys from server-bound `inputs`.
- Added `crates/tammad/tests/blocks_v1_pr10h.rs` with an executable Claude `stream-json` stand-in script driven through `DaemonStepExecutor`, `ProviderHub`, `BlocksV1RunLoop`, and `Workflows`.

## What we learned
- `DaemonStepExecutor::pre_start_input` runs while `BlockDriver` holds the workflow SQLite write mutex; any SQLite lookups from `pre_start_input` (such as reviewer author checks and program trial checks) must use separate `SQLITE_OPEN_READ_ONLY` connections to avoid self-deadlock.
- Workspace `cargo fmt` uses edition 2021 import ordering, so formatting edited files with `rustfmt --edition 2021` avoids format-gate diffs.

## Open
- Remaining `blocks.v1` piece 1 hardening PRs (10i, 10j), live window end-to-end verification, and PR 11 (`SUPPORTED_BLOCKS_V1_PIECE = 1` switch flip).
