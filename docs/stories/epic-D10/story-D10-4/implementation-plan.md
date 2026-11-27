# Implementation Plan — Story D10-4: Local tammad Reading Room and 17 Document HTML Publishers

## Scope & Deliverable

Reuse D2 writer contracts and D10-2/3 reader and decision contracts. Provide the local release demonstration before hosted rollout.

## Pre-Reading

- [Story D10-4](./D10-4-local-tammad-reading-room-and-17-doc-html-publishers.md)
- [Reading Room architecture](../../../architecture/READING-ROOM-AND-DECISION-SERVER.md)
- [System design](../../../architecture/SYSTEM-DESIGN.md)

## Design Decisions

- Register bounded commands on OS-authenticated IPC, integrate SQLite WAL and private scoped blob files, and expose only scoped local content reads.
- Expose the same projections and typed mutation via the paired gateway. Keep push generic and reauthorize queued commands before commit.

## Implementation Steps

1. **Offline daemon** (AC1). Register bounded commands on OS-authenticated IPC, integrate SQLite WAL and private scoped blob files, and expose only scoped local content reads.

2. **Registry coverage** (AC2). Bind renderer dispatch to the versioned registry. Apply redaction before serialization, pin source provenance and render local diffs/charts with same-bundle assets.

3. **Task View and ADL** (AC3). Publish the Inbox projection from the durable cursor. Bind current bookmark and revision to response schema and route acceptance through D4 policy and command receipt.

4. **Mobile paired view** (AC4). Expose the same projections and typed mutation via the paired gateway. Keep push generic and reauthorize queued commands before commit.

## Data & Schemas

`PublicationSource{documentId, type, schemaVersion, revision, digest, checkpoint}; GateBinding{workspace, project, decisionRevision, bookmarkId, workflowGeneration, responseSchema}; DaemonReceipt{sourceEventId, effectId}.`

## Events

READING_ROOM.LOCAL.PUBLISHED and D4 canonical bookmark resolution and scheduler wakeup events. Include tenant and applicable project coordinates on durable records. Keep raw credentials and artifact contents out of logs.

## TDD Test Plan

Exercise each contract through the normal route, IPC command or browser entry point with disposable fixtures.

- **`offline_room_recovery` (AC1).** Disable networking and run the full publish-to-answer sequence. Kill after file write and after metadata commit and reconcile safely.
- **`typed_renderer_contract` (AC2).** Render valid shared fixtures for every type, reject invalid revisions and compare bytes and anchor IDs on repeated runs. Verify private fields stay excluded.
- **`gate_resume_once` (AC3).** Replay and reorder events, republish after a vote and restart after commit before wakeup. Verify orc wakes once and wrong-workspace receipts fail.
- **`mobile_gate_round_trip` (AC4).** Reconnect after a conflicting desktop answer and after device revoke. Verify stale response handling and absence of plaintext in relay captures.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Offline daemon | 1 | `offline_room_recovery` |
| 2 — Registry coverage | 2 | `typed_renderer_contract` |
| 3 — Task View and ADL | 3 | `gate_resume_once` |
| 4 — Mobile paired view | 4 | `mobile_gate_round_trip` |

## Dependencies & Sequencing

- [Epic D4](../../epic-D4/README.md)
- [D10-1 tenant boundary](../story-D10-1/D10-1-multi-tenant-reading-room-isolation-and-storage.md)
- [D10-3 decision contract](../story-D10-3/D10-3-structured-decisions-agreement-and-anchored-comments.md)

Reuse D2 writer contracts and D10-2/3 reader and decision contracts. Provide the local release demonstration before hosted rollout.

## Risks & Mitigations

- Native content transport could inherit shell permissions through configuration. Release only with platform tests against the installed Tauri shell.
