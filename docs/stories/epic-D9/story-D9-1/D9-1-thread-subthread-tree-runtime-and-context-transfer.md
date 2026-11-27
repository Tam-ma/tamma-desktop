# Story D9-1: Thread/Sub-Thread Tree Runtime and Context Transfer

Status: drafted

## User Story

As a **developer coordinating dependent local work**,  
I want to delegate, inspect, redirect and settle a durable tree,  
So that each child keeps its own workspace and conversation lineage.

## Priority

P0 — Required for the local orchestration runtime

## Scope

Durable tree and local execution, Reactive waits, Message modes, Transfers and inspection, Cascading cancellation.

## Architectural Context

The thread runtime extends D2's DCB writer, worktree registry and process supervisor, and consumes D3 native session coverage. A workflow can link several threads while retaining its original lifecycle and bookmark identities. [Thread and config architecture](../../../architecture/ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md)

## Acceptance Criteria

1. **Durable tree and local execution.** Interactive, scheduled, workflow and delegated turns create replayable thread nodes. Roots have null `parent_thread_id`. Child creation enforces same authorized scope, configurable depth (default 4), workspace isolation and autonomy floors. Every agent attempt launches locally through `tammad` with zero CI-runner dispatch.

2. **Reactive waits.** A parent blocked on children enters `waiting_for_children`. Child completion, failure, cancellation, question, approval and provider switch deliver actionable wakeups without parent polling. Restart preserves unresolved approvals and undelivered signals.

3. **Message modes.** `thread_send(auto|queue|steer|restart)` has explicit outcomes. Queue retains order on the active lineage, steer acts during a supported turn, restart supersedes the attempt, and auto reports its selected mode.

4. **Transfers and inspection.** `thread_read`, `thread_transfer(fork|merge_back)` and `worktree_handoff` expose stable lineage. Fork pins a source point and merge_back delivers typed document references, turn diff and summary to the authorized parent. Native handles resume only with verified coverage.

5. **Cascading cancellation.** `task_cancel` fences the entire subtree and settles owned processes, queued work, waits and temporary checkouts. Dirty or foreign content is preserved and cleanup outcomes remain inspectable.

## Technical Notes

Use authenticated command receipts and generation fences for every mutation. Child orchestration wakeups are event-driven. D2 retains responsibility for effect outbox reconciliation. [Implementation plan](./implementation-plan.md)

## Dependencies

- [D2 daemon and event store](../../epic-D2/README.md)
- [D3-5 native continuity](../../epic-D3/story-D3-5/D3-5-mid-run-provider-switching-and-context-handoff.md)
- [D8-2 Git handoff](../../epic-D8/story-D8-2/D8-2-local-source-control-worktrees-and-branch-stacks.md)

## Estimated Effort

8–11 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
