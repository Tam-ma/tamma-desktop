# Story D10-6: Cross-Tenant Isolation and Hostile Sandbox Security Suite

Status: drafted

## User Story

As a **release owner**,  
I want to prove tenant and renderer boundaries under adversarial and concurrent inputs,  
So that shared hosting ships only with repeatable isolation evidence.

## Priority

P0

## Scope

Isolation matrix, Sandbox matrix, Streaming secret scanner, Failure and rollout evidence.

## Architectural Context

Build fixtures alongside D10-1 and D10-2. Complete end-to-end gates after D10-3 through D10-5. [Reading Room architecture](../../../architecture/READING-ROOM-AND-DECISION-SERVER.md)

## Acceptance Criteria

1. **Isolation matrix.** Every route, worker capability and job passes two-tenant rejection tests, including caches, search, exports, backups and live hints.

2. **Sandbox matrix.** Executed hostile fixtures cannot access shell authority or other artifacts in Chromium, Firefox, WebKit and supported native WebViews.

3. **Streaming secret scanner.** Key-shaped uploads return 422 before publication and never echo or persist detected secret material in served or staged objects.

4. **Failure and rollout evidence.** Restore, purge, revoke and replay preserve tenant isolation and release fails on unresolved boundary violations.

## Technical Notes

A fixture that does not execute can pass vacuously. Require execution markers, an authorized control and an asserted denial in every negative fixture. [Implementation plan](./implementation-plan.md)

## Dependencies

- [Epic D2](../../epic-D2/README.md)
- [D10-1 tenant boundary](../story-D10-1/D10-1-multi-tenant-reading-room-isolation-and-storage.md)
- [D10-3 decision contract](../story-D10-3/D10-3-structured-decisions-agreement-and-anchored-comments.md)

## Estimated Effort

8–12 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-27 | 1.0.0 | Initial story draft | Codex |
