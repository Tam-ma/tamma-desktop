# Story D2-2: SQLite WAL DCB Event Store and Projections

Status: drafted

## User Story

As a **workflow operator**,  
I want durable event history and a fast historical view of state,  
So that I can recover from interruptions and inspect a prior decision without changing live execution.

## Priority

P0 — The daemon's event history and projections underpin all workflow and recovery paths

## Scope

SQLite migrations, writer queue, tag boundary checks, transactional projections and receipts, referenced blobs, time-travel query and scrubber indexing. D4 supplies document and ADL domain reducers.

## Architectural Context

The event log is authoritative. Document and workflow projection tables expose the access and replay seams that D4 extends. [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Acceptance Criteria

1. **WAL and append path.** A fresh or upgraded store opens with WAL and foreign keys and allocates strictly increasing committed seqs across restarts. The event schema and tag index support repo, issue, workflow, and provider instance queries across restarts.

2. **DCB concurrency and atomic projections.** Conflicting writers from the same observed head cannot both update a matching scope. Disjoint scopes both succeed. Crash before commit leaves neither event, projection, outbox intent nor receipt. Crash after commit leaves all four.

3. **Blob caps and retention.** Durable references survive restart under cache pressure. LRU eviction stays within the configured expendable cap and exposes an expired result. A failed required write leaves no dangling SQLite reference.

4. **Point-in-time replay and timeline.** Cursor paging returns at most 128 events per page and obeys the frame budget. Replay at any target matches the reference fold. Scrubber counts and milestones stay stable at the pinned head when new events arrive.

5. **Recovery and consistent export.** A running store can export and restore a consistent DB with required blobs. A stalled reader triggers checkpoint telemetry. Unsupported event schema prevents the affected reducer advancing past that event.

## Technical Notes

Read transactions capture a single head with projection state. Signed SQLite integers represent the bounded on-disk range, while wire JSON uses decimal strings. Keep workflow and scope selectors indexed.

## Dependencies

- [D2-1](../story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — Consume the command/cursor interface agreed with the transport. The writer can be tested in-process before transport integration.

## Estimated Effort

8–10 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
