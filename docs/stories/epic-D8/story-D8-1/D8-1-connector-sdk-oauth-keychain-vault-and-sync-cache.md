# Story D8-1: Connector SDK, OAuth Keychain Vault, and Sync Cache

Status: drafted

## User Story

As a **project operator**,  
I want to bind isolated connector accounts and query their synchronized data offline,  
So that every workflow can target the intended host and recover its writes safely.

## Priority

P0 — Shared release foundation

## Scope

Capability and binding isolation, Vault lifecycle, Offline cache, Durable write-through, Budgeted live sync.

## Architectural Context

The daemon owns effective bindings, credentials and durable sync state. [Connector architecture](../../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Acceptance Criteria

1. **Capability and binding isolation.** Two accounts on one host and a third on another host resolve by project and approved org default. Scope loss and stale binding generations block writes with a typed reason.

2. **Vault lifecycle.** OAuth2 PKCE, PAT, GitHub App and SSH/GCM contexts are account-scoped. Refresh, rotation and disconnect survive restart without persisting credentials in SQLite or IPC.

3. **Offline cache.** At 100k entities and 10k PRs, cached list and search query/decode p95 is under 20 ms during sync. Restart resumes from committed cursors and stale rows remain labeled.

4. **Durable write-through.** Repeated command IDs return the same receipt. Ambiguous remote completion is reconciled or remains uncertain without duplicate effects.

5. **Budgeted live sync.** Invalid, duplicate and out-of-order notifications cannot regress cache. Provider reset limits are honored and Linear operations stay at or below 10,000 complexity.

## Technical Notes

Use explicit credential references, per-principal quota buckets and cursor transactions. Bind every mutation to its resource scope and expected generation.

## Dependencies

- [D2-1](../../epic-D2/story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — authenticated command and subscription contracts
- [D2-2](../../epic-D2/story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — durable SQLite transactions and event replay

## Estimated Effort

8–10 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
