# Story D10-4: Local tammad Reading Room and 17 Document HTML Publishers

Status: drafted

## User Story

As a **developer working offline**,  
I want to publish and review typed artifacts in Task View,  
So that my workflow can continue without internet access.

## Priority

P0

## Scope

Offline daemon, Registry coverage, Task View and ADL, Mobile paired view.

## Architectural Context

Reuse D2 writer contracts and D10-2/3 reader and decision contracts. Provide the local release demonstration before hosted rollout. [Reading Room architecture](../../../architecture/READING-ROOM-AND-DECISION-SERVER.md)

## Acceptance Criteria

1. **Offline daemon.** Publish, browse, search and answer without network or cloud credentials and recover state after daemon restart.

2. **Registry coverage.** All 17 D4 document types render escaped deterministic HTML with stable anchors, lineage and useful typed sections.

3. **Task View and ADL.** Task View links the artifact to its pending gate. A valid, settled decision resumes the bound workflow once.

4. **Mobile paired view.** Paired mobile can read authorized artifacts and submit revision-bound responses over D7.

## Technical Notes

Native content transport could inherit shell permissions through configuration. Release only with platform tests against the installed Tauri shell. [Implementation plan](./implementation-plan.md)

## Dependencies

- [Epic D4](../../epic-D4/README.md)
- [D10-1 tenant boundary](../story-D10-1/D10-1-multi-tenant-reading-room-isolation-and-storage.md)
- [D10-3 decision contract](../story-D10-3/D10-3-structured-decisions-agreement-and-anchored-comments.md)

## Estimated Effort

10–14 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-27 | 1.0.0 | Initial story draft | Codex |
