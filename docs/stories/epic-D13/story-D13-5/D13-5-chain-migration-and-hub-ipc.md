# Story D13-5: Migration of Saved Chains & Hub/IPC Wiring

**Status:** drafted  
**Priority:** P0  
**PR:** PR B — Routing  
**Architecture:** [MODEL-ROUTING.md §7–8](../../../architecture/MODEL-ROUTING.md#7-migration-of-existing-saved-chains)

## User Story

As an **existing Tamma Desktop user upgrading**,  
I want my saved role chains to migrate automatically into the new three-list routing format without losing my preferences or switching policies,  
So that upgrading is seamless and nothing breaks on startup.

## Scope

- **Persistence (`crates/tamma-providers/src/hub.rs`):**
  - Add `routing: ModelRoutingConfig` to `HubState` (with `#[serde(default)]` so existing `state.json` files load cleanly).
  - Recompute and materialize derived global `ProviderChain`s into `ChainConfig.chains` on every routing edit, account register/remove/enable/disable, and catalog refresh.
- **One-time migration (`crates/tamma-providers/src/model_routing.rs` + `hub.rs`):**
  - On `ProviderHub::open`, when `!state.routing.migrated`, derive `company_accounts`, `third_party_order`, and `role_models` from existing `ChainConfig.chains`.
  - Resolve empty `model: ""` entries via `account.default_model` or first offered model.
  - Preserve `SwitchPolicy` (`mode`, `preemptive_threshold_pct`, `auto_return_on_recovery`, `role_models` allow/deny) and any project-scoped chains verbatim.
  - Set `migrated = true`, record `RoutingMigrationNotice` if any simplification occurred, persist atomically, and emit `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED`.
- **Events (`crates/tamma-providers/src/events.rs`):**
  - Add `PROVIDER_FAILOVER.MODEL_ROUTING.UPDATED` and `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED`.
  - Keep `PROVIDER_FAILOVER.CHAIN.UPDATED` emitted on every derived chain change.
- **IPC & Tauri wiring:**
  - Add `provider.routing.get`, `provider.routing.set` (CAS on `expected_revision`), and `provider.routing.migration.dismiss` in `crates/tammad/src/ipc/providers.rs`, `apps/desktop/src-tauri/src/daemon_op_cases.rs`, and `apps/desktop/src/lib/ipc/daemon-ops.ts`.
  - Keep `provider.roles.get` working for backward-compatible readers.

## Acceptance Criteria

1. **D13-5.AC1 · Idempotent migration.** Opening an existing `state.json` with saved flat `desktop-*` chains migrates them into `ModelRoutingConfig`, preserves `SwitchPolicy` and allow/deny rules, and sets `migrated = true`. Re-opening does not re-run migration or overwrite post-migration edits.
2. **D13-5.AC2 · Empty default model migration.** Legacy entries with `model: ""` resolve cleanly using the account's `default_model` (or first offered model) without failing startup.
3. **D13-5.AC3 · CAS concurrency on updates.** `provider.routing.set` rejects stale `expected_revision` with a conflict error and bumps `ChainConfig.revision` on success.
4. **D13-5.AC4 · Runtime compatibility.** Existing `provider.routing.simulate`, `provider.routing.select`, `provider.turn.run`, and `provider.roles.get` continue passing all existing workspace tests against the derived chains.
5. **D13-5.AC5 · Events emitted with no secrets.** Migration and updates emit `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED`, `PROVIDER_FAILOVER.MODEL_ROUTING.UPDATED`, and `PROVIDER_FAILOVER.CHAIN.UPDATED` with IDs/counts only.

## Tests

- Migration tests in `crates/tamma-providers/tests/model_routing_migration.rs`:
  - Multi-account Claude + Antigravity + OpenCode legacy flat chains → expected 3 lists + preserved `SwitchPolicy` + allow/deny rules.
  - Legacy empty `model: ""` entry resolved via `default_model`.
  - Project-scoped chain preserved alongside global migrated routing.
  - Idempotency: reopening after user edit keeps user edit intact.
  - Dismissible `migration_notice` cleared via `provider.routing.migration.dismiss`.
- Daemon RPC tests in `crates/tammad/tests/provider_turns.rs` for `provider.routing.get`, `provider.routing.set` (including stale revision conflict), and live turn dispatch using derived chains.
- `apps/desktop/src-tauri` `cargo check --locked` and `daemon_op_cases` round-trip tests pass.
