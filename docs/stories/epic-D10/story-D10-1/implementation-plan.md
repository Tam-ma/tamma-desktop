# Implementation Plan — Story D10-1: Multi-Tenant Reading Room Isolation and Storage

## Scope & Deliverable

D10-1 establishes the hosted tenancy, storage and authorization contracts for every downstream story.

## Pre-Reading

- [Story D10-1](./D10-1-multi-tenant-reading-room-isolation-and-storage.md)
- [Reading Room architecture](../../../architecture/READING-ROOM-AND-DECISION-SERVER.md)
- [System design](../../../architecture/SYSTEM-DESIGN.md)

## Design Decisions

- Bind issuer/subject and WebAuthn RP to stable account IDs. Make personal creation idempotent. Resolve workspace before opening its DO and recheck membership and invite issuer inside the writer.
- Commit manifest, search and outbox together after authority and base checks. Pin staged/reused objects, fence the reaper and restore by generation, and rotate capabilities before reopen.

## Implementation Steps

1. **Workspace identity** (AC1). Bind issuer/subject and WebAuthn RP to stable account IDs. Make personal creation idempotent. Resolve workspace before opening its DO and recheck membership and invite issuer inside the writer.

2. **Tenant-local data** (AC2). Bind DO identity to the canonical tenant and use composite project parents. Keep derived maps and FTS in the tenant database and filter authorized projects before limits.

3. **Blob and key isolation** (AC3). Store immutable object IDs under the verified tenant prefix. Derive keys by tenant, purpose and epoch and bind encrypted bytes to their object coordinates. Check project proof before reuse.

4. **Atomic publish and recovery** (AC4). Commit manifest, search and outbox together after authority and base checks. Pin staged/reused objects, fence the reaper and restore by generation, and rotate capabilities before reopen.

## Data & Schemas

`TenantContext{tenantId, generation, subject, grantEpoch}; Workspace{type, lifecycle}; Membership; ProjectGrant; Blob{sha256, objectId, keyEpoch}; Upload{baseVersion, stageGeneration}; IdempotencyReceipt{actor, operation, digest}.`

## Events

WORKSPACE.PROVISIONED, WORKSPACE.GRANT.CHANGED, READING_ROOM.VERSION.COMMITTED and READING_ROOM.BLOB.REAPED. Include tenant and applicable project coordinates on durable records. Keep raw credentials and artifact contents out of logs.

## TDD Test Plan

Exercise each contract through the normal route, IPC command or browser entry point with disposable fixtures.

- **`workspace_authority` (AC1).** Race first login and invite redemption with issuer removal. Revoke team A membership and verify personal workspace and team B stay reachable.
- **`scoped_routes_and_search` (AC2).** Seed identical IDs, Arabic search terms and enough hidden hits to saturate a result page. Exercise resource-only routes and compare authorized results and error shapes.
- **`independent_blob_ownership` (AC3).** Upload identical bytes to two tenants, compare object keys and ciphertext, swap ciphertext and test hash-only reuse with no prior proof.
- **`publish_gc_restore_races` (AC4).** Kill between upload, catalog insert and publish. Race reaper with pins, replay cleanup and restore A while B stays live.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Workspace identity | 1 | `workspace_authority` |
| 2 — Tenant-local data | 2 | `scoped_routes_and_search` |
| 3 — Blob and key isolation | 3 | `independent_blob_ownership` |
| 4 — Atomic publish and recovery | 4 | `publish_gc_restore_races` |

## Dependencies & Sequencing

- [Epic D2](../../epic-D2/README.md)

D10-1 establishes the hosted tenancy, storage and authorization contracts for every downstream story.

## Risks & Mitigations

- Cross-tenant storage credentials are broad at the infrastructure level. Centralize prefix construction and test the storage gateway independently of route checks.
