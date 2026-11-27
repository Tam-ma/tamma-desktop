# Implementation Plan — Story D10-6: Cross-Tenant Isolation and Hostile Sandbox Security Suite

## Scope & Deliverable

Build fixtures alongside D10-1 and D10-2. Complete end-to-end gates after D10-3 through D10-5.

## Pre-Reading

- [Story D10-6](./D10-6-cross-tenant-isolation-and-hostile-sandbox-security-suite.md)
- [Reading Room architecture](../../../architecture/READING-ROOM-AND-DECISION-SERVER.md)
- [System design](../../../architecture/SYSTEM-DESIGN.md)

## Design Decisions

- Enumerate routes and methods with default-deny coverage. Compare tenant A observations before and after tenant B changes, including cursor and quota outcomes.
- Inject failures at commit, object deletion, live dispatch and registry updates. Run versioned tenant backup/restore and verify epoch fences before staged enablement.

## Implementation Steps

1. **Isolation matrix** (AC1). Enumerate routes and methods with default-deny coverage. Compare tenant A observations before and after tenant B changes, including cursor and quota outcomes.

2. **Sandbox matrix** (AC2). Use positive execution markers and assert denied privileged actions, navigation, fetches, bridge writes and media escapes. Record WebRTC and DNS behavior separately.

3. **Streaming secret scanner** (AC3). Apply bounded streaming rules to local and cloud ingress. Retain matcher state over chunk boundaries, roll back staging and emit only rule class.

4. **Failure and rollout evidence** (AC4). Inject failures at commit, object deletion, live dispatch and registry updates. Run versioned tenant backup/restore and verify epoch fences before staged enablement.

## Data & Schemas

`TestTenantFixture{tenant, projects, actors, collidingIds}; RouteMatrix{route, credentialClass, requiredGrant}; Evidence{fixture, engine, assertion, result}.`

## Events

Use redacted test evidence for upload rejection, denied routing, revoked attachments and restore boundaries. Include tenant and applicable project coordinates on durable records. Keep raw credentials and artifact contents out of logs.

## TDD Test Plan

Exercise each contract through the normal route, IPC command or browser entry point with disposable fixtures.

- **`tenant_isolation_matrix` (AC1).** Fail CI if an uncovered route is registered. Seed identical slugs, bytes, terms and IDs and run negative and same-tenant positive cases.
- **`hostile_reader_matrix` (AC2).** Run against the actual app/content split and validate all required assertions per engine, including native IPC and viewer checks.
- **`scanner_stream_boundaries` (AC3).** Split synthetic keys at each byte boundary and exercise size/policy failures, harmless near misses, retries and redaction of errors and logs.
- **`isolation_release_rehearsal` (AC4).** Restore A while B is active, race purge with publish and wake delivery, and prove the previous generation cannot serve or notify.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Isolation matrix | 1 | `tenant_isolation_matrix` |
| 2 — Sandbox matrix | 2 | `hostile_reader_matrix` |
| 3 — Streaming secret scanner | 3 | `scanner_stream_boundaries` |
| 4 — Failure and rollout evidence | 4 | `isolation_release_rehearsal` |

## Dependencies & Sequencing

- [Epic D2](../../epic-D2/README.md)
- [D10-1 tenant boundary](../story-D10-1/D10-1-multi-tenant-reading-room-isolation-and-storage.md)
- [D10-3 decision contract](../story-D10-3/D10-3-structured-decisions-agreement-and-anchored-comments.md)

Build fixtures alongside D10-1 and D10-2. Complete end-to-end gates after D10-3 through D10-5.

## Risks & Mitigations

- A fixture that does not execute can pass vacuously. Require execution markers, an authorized control and an asserted denial in every negative fixture.
