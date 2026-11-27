# Implementation Plan — Story D10-5: Multi-User Agent Connect, Live Events, and Tamma Bridge

## Scope & Deliverable

Requires D10-1 tenancy, D10-3 events and D10-4 gate receipts. Live is opt-in with polling recovery.

## Pre-Reading

- [Story D10-5](./D10-5-multi-user-agent-connect-live-events-and-tamma-bridge.md)
- [Reading Room architecture](../../../architecture/READING-ROOM-AND-DECISION-SERVER.md)
- [System design](../../../architecture/SYSTEM-DESIGN.md)

## Design Decisions

- Generate secrets client-side, hash and tenant-pepper verifiers, transact approval and issue immutable scopes. Store secrets in the credential vault.
- Use D8 capability negotiation, vault, pinned origin, redirect and address policy. Namespace all records by connector instance and stop jobs on unlink.

## Implementation Steps

1. **Agent pairing** (AC1). Generate secrets client-side, hash and tenant-pepper verifiers, transact approval and issue immutable scopes. Store secrets in the credential vault.

2. **Live hints** (AC2). Use short-lived signed single-use tickets, tenant/project DO keys and attachment grants. Dispatch only committed project sequence hints after reauthorization.

3. **Durable consumers** (AC3). Use process-lifetime file locking and atomic cursor writes. Reconcile on connect and periodic timer. Deliver JSON via stdin and admit typed receipts through daemon policy.

4. **External Lawh** (AC4). Use D8 capability negotiation, vault, pinned origin, redirect and address policy. Namespace all records by connector instance and stop jobs on unlink.

## Data & Schemas

`Pairing{tenant, keyId, digest, codeMac, expiry}; LiveTicket{tenant, project, keyId, grantEpoch, nonce, expiry}; Cursor{server, tenant, project, agent, mode, filter, seq}; ConnectorBinding{workspace, origin, instance, projectMap}.`

## Events

READING_ROOM.AGENT.PAIRED, READING_ROOM.AGENT.REVOKED and project-local durable events with sequence-only hints. Include tenant and applicable project coordinates on durable records. Keep raw credentials and artifact contents out of logs.

## TDD Test Plan

Exercise each contract through the normal route, IPC command or browser entry point with disposable fixtures.

- **`pairing_scope_and_revoke` (AC1).** Try redeeming the code in a second workspace, race duplicate approval and remove the sponsor while uploading.
- **`live_route_and_revocation` (AC2).** Connect to colliding project IDs across tenants, forge a ticket route, hibernate sockets and revoke before next dispatch.
- **`cursor_and_receipt_replay` (AC3).** Drop hints, kill after delivery before checkpoint, race lock ownership and check separate mode/filter/tenant cursors plus exactly one local gate effect.
- **`external_source_binding` (AC4).** Connect two test instances with colliding IDs, simulate redirected or rebound origin, revoke the connector and attempt an unbound workflow approval.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Agent pairing | 1 | `pairing_scope_and_revoke` |
| 2 — Live hints | 2 | `live_route_and_revocation` |
| 3 — Durable consumers | 3 | `cursor_and_receipt_replay` |
| 4 — External Lawh | 4 | `external_source_binding` |

## Dependencies & Sequencing

- [Epic D8](../../epic-D8/README.md)
- [D10-1 tenant boundary](../story-D10-1/D10-1-multi-tenant-reading-room-isolation-and-storage.md)
- [D10-3 decision contract](../story-D10-3/D10-3-structured-decisions-agreement-and-anchored-comments.md)

Requires D10-1 tenancy, D10-3 events and D10-4 gate receipts. Live is opt-in with polling recovery.

## Risks & Mitigations

- The remote service can lag or redeliver. Treat hints as wakeups, then reconcile from the authenticated durable feed.
