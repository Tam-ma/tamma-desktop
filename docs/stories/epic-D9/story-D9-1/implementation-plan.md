# Implementation Plan — Story D9-1: Thread/Sub-Thread Tree Runtime and Context Transfer

## Scope & Deliverable

The thread runtime extends D2's DCB writer, worktree registry and process supervisor, and consumes D3 native session coverage. A workflow can link several threads while retaining its original lifecycle and bookmark identities. Planned source locations are `crates/tamma-workflows/src/threads.rs`, `crates/tamma-store/src/thread_projection.rs`.

## Pre-Reading

- [Story D9-1](./D9-1-thread-subthread-tree-runtime-and-context-transfer.md)
- [Master system design and ADR-D7](../../../architecture/SYSTEM-DESIGN.md#adr-d7-local-direct-execution-agent-runtime-replacing-saas-ci-runner-dispatch)
- [Thread and config architecture](../../../architecture/ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md)
- [Local event sourcing and workflow execution](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)
- [Provider contracts and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Design Decisions

- Commit thread intent and parent-visible state before external I/O. Scope DCB fences by tree and attempt generations.
- Preserve native provider lineage through D3. Use the canonical thread and checkpoint as the continuity source.

## Implementation Steps

1. **Durable tree and local execution** (AC1). thread_tree_local_replay

2. **Reactive waits** (AC2). child_wakeup_recovery

3. **Message modes** (AC3). thread_send_modes

4. **Transfers and inspection** (AC4). thread_transfer_coverage

5. **Cascading cancellation** (AC5). thread_cancel_subtree

## Data & Schemas

`Thread { thread_id: UUIDv7, parent_thread_id?, root_workflow_id?, role_id, provider_instance_id?, model_id?, options, workspace_mode, worktree_path?, branch?, work_state, autonomy_level, generation, last_seq }`; index parent and workflow. `ThreadAttempt` binds generation, provider run ordinal and effect ID. `ChildWait` binds parent generation, child, event sequence and reason; persist consumed wakeups. `ProviderThreadCoverage` uses D3's branch/generation, exact run ordinals and applied handoff IDs, with private references for native handles.

## Events

`THREAD.CREATE.COMMITTED`, `THREAD.STATE.CHANGED`, `THREAD.CHILD.SIGNALLED`, `THREAD.TRANSFER.COMMITTED`, `THREAD.CANCEL.REQUESTED` and `THREAD.CANCEL.SETTLED`. Tag by workflow, repository, thread and relevant parent/instance. Reuse D3 transfer events and join them by attempt and source point.

## TDD Test Plan

Write fixtures against the acceptance contract and exercise the normal daemon entry point alongside isolated reducers or adapters.

- **`Project thread rows through the DCB writer. Reserve thread, parent edge, checkout and effect in one decision. Resolve `shared`, `worktree`, `scratch` via D2/D8 ownership and base rules. Fence concurrent writable shared work; use local CLI/ACP/BYOK adapters with PTY supervision and bounded machine/account slots. Model idle, working, waiting_for_children, waiting_for_approval, waiting_for_ci and terminal completed/failed/cancelled states.` (AC1).** Exercise interactive root, scheduled root, nested delegate and explicit unpublished base with a temporary Git repository and fake local adapters. Race depth/scope changes and kill between checkout and launch. Compare genesis fold and live projection and assert zero agent CI dispatches.
- **`Write child notices and parent wait matching atomically. Drain durable pending notices on subscription and startup, and schedule a coalesced parent turn through a unique effect key. A notification does not consume the child's approval bookmark. Register waits with a high-water cursor to catch children that finish first.` (AC2).** Complete before wait registration and crash after commit before delivery. Inject duplicate signals and concurrent approval responses. Assert one logical wake per notice and zero orchestration polling ticks.
- **`Queue is durable FIFO. Auto starts an idle thread, steers when supported and eligible, otherwise queues. Explicit unsupported steer returns a typed error. Restart seals the prior attempt, reconciles uncertain effects, fences callbacks and resumes from the selected source point. Reject terminal sends unless the caller creates a fork.` (AC3).** Run each mode through IPC with steer-capable and incapable adapters, retries, approval waits and stale callbacks. Assert message receipts, deterministic ordering and a single mutating attempt.
- **`Pin source ordinal, event sequence and checkout checkpoint. Reuse D3 native fork or portable handoff. Keep parent canonical history independent. Merge back by idempotent receipt with revision refs; route any Git application through D8 preview, policy and destination CAS. Validate promotion against the current workspace generation.` (AC4).** Fork from an earlier checkpoint, switch account, return to a covered native session and replay merge_back. Race destination edits and assert intact source and no implicit Git changes.
- **`Commit a subtree cancellation cut that prevents concurrent descendant admission even when cleanup is pending. Revoke bookmarks and stop owned process groups with generation checks. Reconcile pending effects and release slots before settling. Delegate authorized pruning to D2/D8 ownership checks.` (AC5).** Race a grandchild launch and approval response against cancellation, restart during cleanup and inject a dirty checkout. Assert no stale writes, eventual slot release and preserved dirty files.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Durable tree and local execution | 1 | `Project thread rows through the DCB writer. Reserve thread, parent edge, checkout and effect in one decision. Resolve `shared`, `worktree`, `scratch` via D2/D8 ownership and base rules. Fence concurrent writable shared work; use local CLI/ACP/BYOK adapters with PTY supervision and bounded machine/account slots. Model idle, working, waiting_for_children, waiting_for_approval, waiting_for_ci and terminal completed/failed/cancelled states.` |
| 2 — Reactive waits | 2 | `Write child notices and parent wait matching atomically. Drain durable pending notices on subscription and startup, and schedule a coalesced parent turn through a unique effect key. A notification does not consume the child's approval bookmark. Register waits with a high-water cursor to catch children that finish first.` |
| 3 — Message modes | 3 | `Queue is durable FIFO. Auto starts an idle thread, steers when supported and eligible, otherwise queues. Explicit unsupported steer returns a typed error. Restart seals the prior attempt, reconciles uncertain effects, fences callbacks and resumes from the selected source point. Reject terminal sends unless the caller creates a fork.` |
| 4 — Transfers and inspection | 4 | `Pin source ordinal, event sequence and checkout checkpoint. Reuse D3 native fork or portable handoff. Keep parent canonical history independent. Merge back by idempotent receipt with revision refs; route any Git application through D8 preview, policy and destination CAS. Validate promotion against the current workspace generation.` |
| 5 — Cascading cancellation | 5 | `Commit a subtree cancellation cut that prevents concurrent descendant admission even when cleanup is pending. Revoke bookmarks and stop owned process groups with generation checks. Reconcile pending effects and release slots before settling. Delegate authorized pruning to D2/D8 ownership checks.` |

## Dependencies & Sequencing

- [D2 daemon and event store](../../epic-D2/README.md)
- [D3-5 native continuity](../../epic-D3/story-D3-5/D3-5-mid-run-provider-switching-and-context-handoff.md)
- [D8-2 Git handoff](../../epic-D8/story-D8-2/D8-2-local-source-control-worktrees-and-branch-stacks.md)

Land the thread projection and durable execution first, then add wakeups, transfers and recovery tests before D9-2 connects resident orchestration.

## Risks & Mitigations

- Crash after launch can leave an uncertain effect. Reconcile by durable intent and process birth identity before retry.
- A missed wakeup could strand a parent. Commit the wait boundary and notice together and recover undelivered work from the durable cursor.
