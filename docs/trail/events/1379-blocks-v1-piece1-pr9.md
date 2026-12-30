---
schema: 1
kind: pr
pr: 1379
title: Wire blocks.v1 daemon IPC surface, card work display, app cards, and OrcRow integration (PR 9)
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Wired the `blocks.v1` piece-1 daemon IPC surface and Desktop screens while keeping `SUPPORTED_BLOCKS_V1_PIECE = 0`:
- Added `Workflows::blocks_v1_{status,start,answer,message,stop,list,report}` in `crates/tamma-workflows/src/blocks_v1/service_ipc.rs` and wired `crates/tammad/src/ipc/blocks_v1.rs` into the daemon RPC router (`blocks_v1.start` refuses while piece == 0; `blocks_v1.answer` fails closed by default with `work_showable = false` and requires live snapshot for `yes` / `tick_checked`).
- Added `DriverOutcome::WhereBlockNumberMismatch` in `BlockDriver::init_or_resume_block` when an unfinished local block sees a different server block number from `where` with no report waiting (preserving local work without auto-ending), paired with the `where_block_mismatch` card (`"The server is at another place in this run than this computer"`, `"Look again"` / `"End the run"`).
- Updated `BlocksV1Card.svelte` to render shown `workItems` (with `"Only a part"` badges) and the `"Take these as they are"` tick label, added `buildAppCardModel` for all 8 app cards and all 4 last-answer button labels in `blocks-v1.ts`, and wired `BlocksV1Card` / `BlocksV1EndReport` into `OrcRow.svelte`.
- Added unit and integration coverage in `blocks-v1.test.ts` (10/10 vitest, `svelte-check` 0 errors/0 warnings) and `blocks_v1_piece1_pr9.rs`.

## What we learned
- IPC parameter defaults on approval endpoints must fail closed just like `DriverPort`: defaulting `work_showable` to `false` and requiring explicit live snapshot fields for `yes` or `tick_checked` prevents an unverified caller from accidentally approving unshown or stale work.
- Passing `is_yes` into `handle_choice_with_words`'s `is_no` parameter was an easy sign-inversion bug caught by reading `service_ipc.rs` line by line before opening the PR.
