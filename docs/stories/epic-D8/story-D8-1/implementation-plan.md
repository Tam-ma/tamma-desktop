# Implementation Plan — Story D8-1: Connector SDK, OAuth Keychain Vault, and Sync Cache

## Scope & Deliverable

Deliver capability and binding isolation, Vault lifecycle, Offline cache, Durable write-through, Budgeted live sync through the daemon's normal command and subscription entry points. The target source paths describe the planned workspace.

## Pre-Reading

- [Story D8-1](./D8-1-connector-sdk-oauth-keychain-vault-and-sync-cache.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Connector architecture](../../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Design Decisions

- **D1.** Identity is explicit at dispatch. Use binding generations to fence effects after a relink.
- **D2.** Vault changes commit by reference. Activate a new version only after its secret is stored.
- **D3.** Retry relies on observable evidence. Retain unclear outcomes for reconciliation.

## Implementation Steps

1. **Capability and binding isolation** (AC1). Implement `crates/tamma-connectors/src/registry.rs`. Brand account, scope, resource and binding identities. Intersect adapter, grant and policy capabilities per resource and reject stale generations at enqueue and dispatch.

2. **Vault lifecycle** (AC2). Implement `crates/tamma-connectors/src/vault.rs`. Implement state-bound callbacks, native vault handles, staged rotation and per-principal refresh leases. Enforce account-scoped Git helper and SSH contexts.

3. **Offline cache** (AC3). Implement `crates/tamma-connectors/src/cache.rs`. Migrate the seven architecture tables and edge/search indexes. Commit pages, tombstones, indexes and cursor atomically and report observed coverage.

4. **Durable write-through** (AC4). Implement `crates/tamma-connectors/src/outbox.rs`. Persist admission, preconditions and policy alongside command receipt. Lease per entity, reconcile unknown completion and commit terminal state with projection updates.

5. **Budgeted live sync** (AC5). Implement `crates/tamma-connectors/src/sync.rs`. Implement signed invalidations, scoped repair and keyed scheduling. Budget GitHub REST, GraphQL and secondary limits and Linear endpoint/request/complexity independently.

## Data & Schemas

`AccountKey { provider, origin, principalId, installationId? }`, `Binding { id, generation, purpose, scope, accountId, resourceId }`, `Capability { operation, state, reason, observedAt }`. Use the seven SQLite tables in the architecture. Store leases, retry deadlines and observed versions alongside durable receipts.

## Events

Emit `CONNECTOR.ACCOUNT.CHANGED`, `CONNECTOR.SYNC.COMMITTED`, `CONNECTOR.MUTATION.SETTLED` with scoped identity, correlation ID and generation or observation where applicable. Keep credentials and raw private artifacts outside the event envelope. Projection replay suppresses remote effects.

## TDD Test Plan

Write each fixture against its acceptance contract first. Exercise both the normal daemon entry point and applicable isolated seams.

- **`binding_scope_and_generation` (AC1).** Race relink against dequeuing and use two tenants with the same display name.
- **`vault_rotation_and_isolation` (AC2).** Inject callback state mismatch, vault lock and crash between staged credential and registry commit. Scan receipts for secret canaries.
- **`offline_cache_p95_and_resume` (AC3).** Cut power between page writes and cursor commit and benchmark indexed list/check/search workloads.
- **`outbox_ambiguous_dispatch` (AC4).** Drop the response after provider creation and restart before receipt commit, with and without unique match evidence.
- **`sync_gap_and_budget` (AC5).** Inject delivery gap, partial GraphQL error, shared-principal aliases and throttling while foreground refresh remains scheduled.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Capability and binding isolation | 1 | `binding_scope_and_generation` |
| 2 — Vault lifecycle | 2 | `vault_rotation_and_isolation` |
| 3 — Offline cache | 3 | `offline_cache_p95_and_resume` |
| 4 — Durable write-through | 4 | `outbox_ambiguous_dispatch` |
| 5 — Budgeted live sync | 5 | `sync_gap_and_budget` |

## Dependencies & Sequencing

- [D2-1](../../epic-D2/story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — authenticated command and subscription contracts
- [D2-2](../../epic-D2/story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — durable SQLite transactions and event replay

Land identity and vault contracts first, then transactional reads, outbox recovery and provider scheduling.

## Risks & Mitigations

- Credential rotation may fail after vault write. Reconcile the staged generation at startup.
- Provider limits can be shared across accounts. Budget by effective quota principal.
