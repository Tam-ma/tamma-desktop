# Story D13-6: Migration of Saved Chains, Flat-Ranking Writers & Hub/IPC Wiring

**Status:** drafted  
**Priority:** P0  
**PR:** PR B — Routing  
**Architecture:** [MODEL-ROUTING.md §7–8](../../../architecture/MODEL-ROUTING.md#7-migration-of-saved-chains--flat-ranking-writers)

## User Story

As an **existing Tamma Desktop or CLI user upgrading**,  
I want my saved chains (primary and secondary), entry restrictions, and switching policies to migrate cleanly once on startup, with all ranking writers and Desktop-only security gates updated,  
So that upgrading loses nothing and no agent or legacy writer can corrupt routing.

## Scope

- **Persistence (`crates/tamma-providers/src/hub.rs`):**
  - Add `routing: ModelRoutingConfig` to `HubState` (`#[serde(default)]`).
  - Recompute and materialize derived global `ProviderChain`s into `ChainConfig.chains` (respecting 0-entry removal and 64-entry cap) on every routing update, account register/remove/enable/disable, and catalog refresh.
- **One-time startup migration (`model_routing.rs` + `hub.rs`):**
  - Inspect both primary and secondary chains across all `WORK_ROLES` (`implementer`/`debugger`/`repairer`/`devops`, `architect`/`planner`, `reviewer`/`security`, `researcher`/`analyst`/`triager`).
  - Derive `provider_accounts`, `third_party_providers`, and `role_models` in first-seen order; resolve empty `model: ""` via `account.default_model` or first verified/built-in model.
  - Translate entry-level `allow_roles` / `deny_roles` into role-level `SwitchPolicy.role_models` rules so no restriction is dropped.
  - Keep `SwitchPolicy` and any project-, task-, or phase-scoped chains untouched.
  - Mark migrated roles in `customized_roles`, set `migrated = true`, store `migration_notice` when secondary chains or entries were adjusted, save atomically, and emit `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED`.
- **Update all flat-ranking writers:**
  - `crates/tamma-providers/src/hub.rs:7208` (`offer_accounts_locked`): route through `ModelRoutingConfig` auto-updates instead of mutating flat chains directly via `roles::offer_accounts`.
  - `apps/desktop/src/lib/settings/rolesPrompt.svelte.ts:166` (`useSuggested`): call `provider.routing.set` with the pre-filled model routing config.
  - `crates/tamma-cli/src/unattended.rs:406`: update unattended setup to write via `provider.routing.set`.
- **IPC, Tauri ops & Desktop-only authorization:**
  - Add `provider.routing.get`, `provider.routing.set` (CAS on `expected_revision`), and `provider.routing.migration.dismiss` in `crates/tammad/src/ipc/providers.rs`, `apps/desktop/src-tauri/src/daemon_op_cases.rs`, and `apps/desktop/src/lib/ipc/daemon-ops.ts`.
  - Gate `"provider.routing.set"` and `"provider.routing.migration.dismiss"` as Desktop-session-only in `crates/tammad/src/ipc/governance.rs:324–328`.
  - Add `PROVIDER_FAILOVER.MODEL_ROUTING.UPDATED` and `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED` events in `crates/tamma-providers/src/events.rs`.

## Acceptance Criteria

1. **D13-6.AC1 · Primary, secondary, and restriction migration.** Migrating saved chains across primary and secondary routing roles preserves `SwitchPolicy`, translates entry `allow_roles`/`deny_roles` without dropping restrictions, preserves project/task/phase chains, and records adjusted secondary roles in `migration_notice`.
2. **D13-6.AC2 · Idempotency.** Re-opening `ProviderHub` after migration and user edits never re-runs migration or overwrites user changes.
3. **D13-6.AC3 · Zero stale flat-ranking writers.** `hub.rs:offer_accounts_locked`, `rolesPrompt.svelte.ts`, and `tamma-cli/src/unattended.rs` all update routing through `ModelRoutingConfig`; none silently overwrite derived flat chains.
4. **D13-6.AC4 · Desktop-only authorization enforced.** Calling `provider.routing.set` or `provider.routing.migration.dismiss` from a non-Desktop / agent session is refused by `governance.rs` with the same error code as `provider.roles.set`.
5. **D13-6.AC5 · CAS & events.** Stale `expected_revision` returns a conflict error; valid writes bump revision and emit `PROVIDER_FAILOVER.MODEL_ROUTING.UPDATED` + `PROVIDER_FAILOVER.CHAIN.UPDATED` with zero secrets or paths.

## Tests

- Migration tests in `crates/tamma-providers/tests/model_routing_migration.rs`:
  - Legacy flat chains (including differing secondary role `security` vs `reviewer`, empty `model: ""`, entry `deny_roles`, and a project-scoped chain) migrate accurately and idempotently.
  - Dismissing `migration_notice` clears it persistently.
- Authorization & RPC tests in `crates/tammad/tests/provider_turns.rs` and governance tests:
  - Non-Desktop caller rejected on `provider.routing.set` and `provider.routing.migration.dismiss`.
  - Desktop caller succeeds, CAS conflict rejected, and `tamma-cli` unattended setup test passes.
- `apps/desktop/src-tauri` `cargo check --locked` and `daemon_op_cases` round-trip tests pass.
