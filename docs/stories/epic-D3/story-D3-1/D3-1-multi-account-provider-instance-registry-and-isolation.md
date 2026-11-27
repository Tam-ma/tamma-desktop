# Story D3-1: Multi-Account Provider Instance Registry and Isolation

Status: drafted

## User Story

As a **developer with separate work and personal subscriptions**,  
I want named accounts and independent authentication and runtime state,  
So that two accounts on the same provider stay isolated during setup, execution and updates.

## Priority

P0 — Independent account identity and credentials underpin every D3 feature

## Scope

Provider driver/instance vocabulary, registry CRUD, profile bootstrap, credential bindings, restricted launch environments and version leases.

## Architectural Context

Adopt t3code's instance-vs-driver split. The Desktop wire driver grammar additionally supports namespaced ACP registry values. [Multi-account providers and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Acceptance Criteria

1. **Instance CRUD and stable identity.** Create two accounts of one driver and independently rename/disable them. Reject duplicate or case-colliding IDs and stale mutations. Preserve a tombstone on removal and round-trip an eligible unknown driver config as disabled.

2. **Vault and profile isolation.** OS-vault entries are instance scoped. Simulated macOS keychain-colliding drivers use separate file-backed profiles. Restart preserves bindings and wrong-account profile resolution fails.

3. **Launch environment.** A provider sees only documented base OS values and its instance's allowed overrides. Inherited cloud/API credentials, agent sockets and runtime injection overrides are absent, including mixed-case Windows variable names.

4. **Safe credential replacement and sign-out.** A generation switch invalidates stale native access. Signing out one account stops its helpers before cleanup and does not affect another. Faulted cleanup is retryable.

5. **Immutable version lease.** A running helper retains version A after version B is promoted. New calls start on B. Collection waits until all A leases are released and recovers correctly across restart.

## Technical Notes

Treat display changes independently of credential/runtime incompatibility. Immutable IDs and tombstones prevent old histories or usage observations attaching to a different account.

## Dependencies

- [D2-1](../../epic-D2/story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — Registry IPC and idempotent mutations
- [D2-2](../../epic-D2/story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Provider account projections and effects

## Estimated Effort

7–9 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
