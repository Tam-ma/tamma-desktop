# Implementation Plan — Story D8-4: Full Linear Connector, Projects, Milestones, Epics, and Docs

## Scope & Deliverable

Deliver workspace topology, Issue hierarchy and fields, Relations and evidence, Project Documents, Live delta and webhook sync through the daemon's normal command and subscription entry points. The target source paths describe the planned workspace.

## Pre-Reading

- [Story D8-4](./D8-4-full-linear-connector-projects-milestones-epics-and-docs.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Connector architecture](../../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Design Decisions

- **D1.** Use native UUIDs and native priority values across ingestion and mutations.
- **D2.** Bootstrap topology first so the UI can mark coverage while issue edges hydrate.
- **D3.** Treat document content as versioned observations and preserve remote drafts.

## Implementation Steps

1. **Workspace topology** (AC1). Implement `crates/tamma-connectors/src/linear/topology.rs`. Pin GraphQL operations, page nodes and joins independently and validate team/project/milestone eligibility.

2. **Issue hierarchy and fields** (AC2). Implement `crates/tamma-connectors/src/linear/issues.rs`. Persist parent edges and field metadata, validate hierarchy and team eligibility, and represent all integer priorities without coercion.

3. **Relations and evidence** (AC3). Implement `crates/tamma-connectors/src/linear/relationships.rs`. Normalize inverse edges, use native IDs for mutations and authorize bounded attachment transfers.

4. **Project Documents** (AC4). Implement `crates/tamma-connectors/src/linear/documents.rs`. Implement paged document reads and scoped mutations with observed revisions and typed conflicts/uncertainty.

5. **Live delta and webhook sync** (AC5). Implement `crates/tamma-connectors/src/linear/sync.rs`. Register authorized subscriptions, map event entities to invalidation streams and reconcile every uncovered resource on schedule.

## Data & Schemas

`LinearEntityKey { accountId, workspaceId, kind, uuid }`, `LinearEdge { source, target, kind, position? }`, `DocumentObservation { projectId, documentId, updatedAt, bodyDigest }`. Use native IDs and adjoin partial projections through independently tracked cursors.

## Events

Emit `TRACKER.LINEAR.PAGE_COMMITTED`, `TRACKER.LINEAR.DOCUMENT_CHANGED` with scoped identity, correlation ID and generation or observation where applicable. Keep credentials and raw private artifacts outside the event envelope. Projection replay suppresses remote effects.

## TDD Test Plan

Write each fixture against its acceptance contract first. Exercise both the normal daemon entry point and applicable isolated seams.

- **`linear_topology_roundtrip` (AC1).** Use two teams, overlapping projects, multiple initiatives and a wrong-project milestone.
- **`linear_issue_fields_roundtrip` (AC2).** Move a child between teams, use duplicate label names and cycle every priority.
- **`linear_relation_and_attachment_scope` (AC3).** Reverse a dependency, remove a duplicate relation and attempt cross-account attachment resolution.
- **`linear_document_observation` (AC4).** Replay rename, body edit, a lost create response and deletion without silently restoring the document.
- **`linear_webhook_graph_repair` (AC5).** Replay invalid signatures, reordered document events, missing milestone updates and permission revocation.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Workspace topology | 1 | `linear_topology_roundtrip` |
| 2 — Issue hierarchy and fields | 2 | `linear_issue_fields_roundtrip` |
| 3 — Relations and evidence | 3 | `linear_relation_and_attachment_scope` |
| 4 — Project Documents | 4 | `linear_document_observation` |
| 5 — Live delta and webhook sync | 5 | `linear_webhook_graph_repair` |

## Dependencies & Sequencing

- [D8-1](../story-D8-1/D8-1-connector-sdk-oauth-keychain-vault-and-sync-cache.md) — Connector SDK, OAuth Keychain Vault, and Sync Cache

Land topology and issue metadata first, then relation/document endpoints and restartable live sync.

## Risks & Mitigations

- Linear can return partial GraphQL data. Preserve the previous projection and checkpoint only completed pages.
- Webhook coverage differs by entity. Reconcile uncovered metadata and deletions via scoped inventories.
