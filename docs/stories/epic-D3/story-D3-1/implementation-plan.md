# Implementation Plan — Story D3-1: Multi-Account Provider Instance Registry and Isolation

## Scope & Deliverable

Ship `tamma-providers` instance services and IPC CRUD with private profiles, credential references and fenced binary version leases. The target source paths below describe the planned workspace.

## Pre-Reading

- [Story D3-1](./D3-1-multi-account-provider-instance-registry-and-isolation.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Multi-account providers and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)
- [t3code provider instance contract](../../../../../t3code/packages/contracts/src/providerInstance.ts)
- [t3code provider isolation guidance](../../../../../t3code/docs/internals/providers.md)

## Design Decisions

- **D1 — Brand instance and driver separately.** Keep instance slug validation and case-fold uniqueness. Support explicit namespaced ACP driver translation at interoperability boundaries.
- **D2 — Credential isolation requires driver conformance.** Select OS-vault keys for Tamma-owned credentials. Force supported isolated file credential mode for Antigravity on macOS. Block new sessions while sign-out is pending.
- **D3 — Immutable version artifacts.** Use a verified staged installation with an atomic current pointer, version lease on launch and process birth identity on cleanup.

## Implementation Steps

1. **Implement `crates/tamma-providers/src/registry.rs` and contracts** (AC1). Brand IDs, validate path-safe slugs, normalize registry key comparison and separate driver config decoding from the account envelope. Write changes through the DCB command port with CAS.

2. **Implement `credentials.rs` and `profiles.rs`** (AC2). Bootstrap owner-only per-instance roots and references. Validate native credential store selection before sign-in. Encrypt Tamma-managed file secrets under OS-backed keys and confine required native stores to private profiles.

3. **Implement `launch_env.rs`** (AC3). Build `env_clear` process contexts with isolated HOME/USERPROFILE/XDG/temp and adapter-specific paths. Resolve authorized secret refs after validation into the actual spawn env and redact logs.

4. **Add authentication lifecycle coordinator** (AC4). Stage new credentials, fence admission, drain or stop owner scope, confirm replacement or clear store, and schedule retryable cleanup. Mark incomplete auth inaccessible.

5. **Implement `installations.rs` and `leases.rs`** (AC5). Verify pinned binaries and atomic install promotion. Resolve and pin under one installation lock, reconcile owned process birth identities on restart and keep unknown ownership until safe.

## Data & Schemas

`ProviderInstance { instanceId, driverKind, displayName, accentColor, enabled, configVersion, config, configGeneration, credentialGeneration, credentialRef?, profileId, state }`. `CredentialRef { backend, opaqueId }` carries no secret bytes. `BinaryLease { leaseId, installationId, driverKind, version, executableDigest, ownerProcessBirth }`. Mutations accept `expectedGeneration` for update, disable and remove. Remove preserves historical account mapping.

## Events

Emit `PROVIDER_INSTANCE.CREATE.SUCCEEDED`, `PROVIDER_INSTANCE.UPDATE.SUCCEEDED`, `PROVIDER_INSTANCE.REMOVE.SUCCEEDED`, and `PROVIDER_INSTANCE.SIGNOUT.REQUESTED/SUCCEEDED/FAILED` with instance ID and generation. Installation events identify artifact/version and result. Never serialize secrets or credential-derived tokens.

## TDD Test Plan

Write the named fixtures with the affected contract or behavior first. Run them against the normal entry point in the relevant integration harness as well as the isolated unit seam where applicable.

- **`account_identity_and_update_conflicts` (AC1).** Exercise create/upsert/disable/remove, two case aliases, stale version with parallel clients, historical query, and disabled unknown-driver fixture.
- **`two_account_mac_keychain_fixture` (AC2).** Run two concurrent account fixtures and assert separate token lookup, isolated profile path/ACL, no plaintext in SQLite and no use of the shared native credential entry.
- **`ambient_environment_canaries` (AC3).** Set provider and Google/cloud token, socket and loader canaries and invoke fake binaries for distinct instances on three platforms.
- **`credential_swap_and_signout_restart` (AC4).** Inject vault error and process exit races; assert old credential survives failed replacement, and only the selected instance loses access after sign-out.
- **`version_promote_lease_race` (AC5).** Race upgrade, spawn and cleanup using staged fixture binaries, then kill/restart the manager and assert running or leased artifacts survive.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Instance CRUD and stable identity | 1 | `account_identity_and_update_conflicts` |
| 2 — Vault and profile isolation | 2 | `two_account_mac_keychain_fixture` |
| 3 — Launch environment | 3 | `ambient_environment_canaries` |
| 4 — Safe credential replacement and sign-out | 4 | `credential_swap_and_signout_restart` |
| 5 — Immutable version lease | 5 | `version_promote_lease_race` |

## Dependencies & Sequencing

- [D2-1](../../epic-D2/story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — Registry IPC and idempotent mutations
- [D2-2](../../epic-D2/story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Provider account projections and effects

Land IDs and transactional registry first. Establish two-account fixture with credential, env and process adapters before init/update integration.

## Risks & Mitigations

- Fixed provider keychain entries can ignore HOME. Require per-driver proof of isolation and use a supported file backend or refuse parallel setup.
- A crash between vault changes and registry commit can orphan secret entries. Stage versioned secret writes, atomically move the reference, and reconcile unused versions after ownership checks.
