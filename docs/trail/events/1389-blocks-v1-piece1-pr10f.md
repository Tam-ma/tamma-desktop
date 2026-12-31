---
schema: 1
kind: pr
pr: 1389
title: "blocks.v1 piece 1 PR 10f: real daemon AI executor, unlocked 3-phase AI execution, PID+start-time restart verification, and sealed pre-run file baselines"
date: 2026-12-31
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added the production AI step execution layer and baseline sealing for `blocks.v1` piece 1 while keeping `SUPPORTED_BLOCKS_V1_PIECE = 0`:

- **Production `DaemonStepExecutor` (`crates/tammad/src/blocks_v1_executor.rs`):** Replaces `UnavailableStepExecutor` in `ipc/blocks_v1.rs::spawn_drive_tick`. Derives `PreStartInput` from real `ProviderHub` accounts, invokes `ProviderHub::run_turn_streaming` with tool limits, read-only enforcement for check steps, reviewer independence (`review_authors` from `blocks_v1_ai_starts`), immediate cancellation via `TurnControl::from_token`, and live OS process PID + start-time reporting via `TurnAnchorSlot` + `OsProcesses::seen`. Executes deterministic `look` and `record` stages strictly within declared stage options, discovers tracked files from the run folder, and records run-deleted files automatically after AI steps.
- **Unlocked 3-phase AI execution (`runner.rs`, `driver.rs`, `service_ipc.rs`, `blocks_v1_loop.rs`, `ipc/blocks_v1.rs`):** Split AI step execution into Phase 1 (short SQLite lock: gate, brief assembly, pre-start persistence, outbound scrub), Phase 2 (no SQLite lock held, running on `tokio::task::spawn_blocking` with a per-run `CancellationToken` cancelled immediately by `blocks_v1.stop`), and Phase 3 (short SQLite lock: re-checks stop/late-no/message/block position and commits or discards late results atomically).
- **Process PID + start-time restart verification (`pre_start.rs`, `service_ipc.rs`, `blocks_v1_loop.rs`):** Persisted `process_pid` and `process_start_time` on `blocks_v1_ai_starts` and wired `check_unfinished_ai_starts_gone` through `ProcessControl::seen(pid).gone_for(start_time)`. Missing PIDs, alive matching processes, and `Seen::Unknown` fail closed on `old_ai_running`; confirmed-gone or PID-reused starts mark finished and allow the run to continue.
- **Sealed pre-run baselines and honest file states (`service_ipc.rs`, `blocks_v1_loop.rs`):** Sealed folder baselines once before step 1 (`blocks_v1_baseline_seals`) with raw SHA-256 fingerprints (`raw_sha256`) and non-fatal handling of uncleanable files (`unshowable`). Unchanged files are omitted from `changed_files`, line-ending/redacted-only byte changes carry an honest summary, and unsealed missing baselines report `earlier_state_unknown`.

## What we learned
- Polling `TurnAnchorSlot` on a lightweight watcher thread and probing `OsProcesses.seen(pid)` immediately writes the child PID and start time in `OsProcesses`'s own units while the AI is still running, avoiding unit mismatches on restart.
- Recording `on_pid` via `Arc<dyn Fn(u32, u64) + Send + Sync>` lets the watcher thread persist the process identity without holding the SQLite connection across the turn.

## Keep doing
- Keep `SUPPORTED_BLOCKS_V1_PIECE = 0` until the caretaker/recovery PR (10g) and live end-to-end window verification complete.
