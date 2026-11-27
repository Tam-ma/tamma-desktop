# Story D10-5: Multi-User Agent Connect, Live Events, and Tamma Bridge

Status: drafted

## User Story

As a **operator connecting agents and an existing Lawh instance**,  
I want to pair agents and receive durable authorized updates,  
So that work in the correct workspace wakes the right agent.

## Priority

P1

## Scope

Agent pairing, Live hints, Durable consumers, External Lawh.

## Architectural Context

Requires D10-1 tenancy, D10-3 events and D10-4 gate receipts. Live is opt-in with polling recovery. [Reading Room architecture](../../../architecture/READING-ROOM-AND-DECISION-SERVER.md)

## Acceptance Criteria

1. **Agent pairing.** A short code authorizes an explicit workspace/project grant once. API requires a tenant-scoped agent key and current sponsor grants.

2. **Live hints.** A ticket attaches to exactly one tenant/project. Revoked listeners receive no new hints, including after hibernation.

3. **Durable consumers.** Wait and listen recover missed hints and advance scoped cursors only on success. Task View and orc deduplicate replay.

4. **External Lawh.** An existing private Lawh copy connects to one workspace via explicit project mapping and scoped credentials.

## Technical Notes

The remote service can lag or redeliver. Treat hints as wakeups, then reconcile from the authenticated durable feed. [Implementation plan](./implementation-plan.md)

## Dependencies

- [Epic D8](../../epic-D8/README.md)
- [D10-1 tenant boundary](../story-D10-1/D10-1-multi-tenant-reading-room-isolation-and-storage.md)
- [D10-3 decision contract](../story-D10-3/D10-3-structured-decisions-agreement-and-anchored-comments.md)

## Estimated Effort

10–14 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-27 | 1.0.0 | Initial story draft | Codex |
