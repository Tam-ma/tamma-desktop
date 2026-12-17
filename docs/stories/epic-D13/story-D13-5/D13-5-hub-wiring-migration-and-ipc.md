# Story D13-5: Hub Wiring, Legacy Chain Migration, Flat-Ranking Writers & IPC/Governance

**Status:** drafted  
**Priority:** P0  
**PR:** PR B — Routing  
**Architecture:** [MODEL-ROUTING.md §5.2, §7–8](../../../architecture/MODEL-ROUTING.md#7-migration-direct-chain-writes--flat-ranking-writers)

## User Story

As an **existing Tamma Desktop or CLI user upgrading**,  
I want `ProviderHub` wired to `ModelRoutingConfig` with seamless migration of saved chains (including secondary chains, tiers, and task-type restrictions), durable unserved role state, updated flat-ranking writers, and proper Desktop/unattended authorization,  
So that upgrading loses nothing, unserved roles stay distinct from unconfigured ones, and no legacy writer or unauthorized client can corrupt routing.

## Scope

- **Hub persistence & materialization (`crates/tamma-providers/src/hub.rs`):**
  - Add `routing: ModelRoutingConfig` to `HubState` (`#[serde(default)]`).
  - Recompute and materialize derived global `ProviderChain`s (and parallel `entry_canonical_models`) on every routing update, account register/remove/enable/disable, and catalog refresh.
  - Update `ProviderHub::ranking_error` (`hub.rs:7054`) to distinguish **unconfigured** (`ROLES.NEEDS_RANKING`) from **configured-but-unserved** (`ROLES.UNSERVED`), preserving durable `role_policies` even when a role has 0 served entries.
- **One-time startup migration (`model_routing.rs` + `hub.rs`):**
  - Inspect primary AND secondary routing chains across all `WORK_ROLES` (`implementer`/`debugger`/`repairer`/`devops`, `architect`/`planner`, `reviewer`/`security`, `researcher`/`analyst`/`triager`).
  - Derive `provider_accounts`, `third_party_providers`, and `role_models`; resolve empty `model: ""` via `account.default_model` or first verified/built-in model.
  - Preserve `ChainEntry.allow_roles`, `ChainEntry.deny_roles` (including `task_type` filters, `chains.rs:683`), explicit `ChainEntry.tier`, and per-role `SwitchPolicy` verbatim (never flattening entry filters into `RoleModels`).
  - Keep project-, task-, and phase-scoped chains untouched in `ChainConfig.chains`.
  - Mark migrated roles in `customized_roles`, set `migrated = true`, record `migration_notice` when secondary chains or entries were adjusted, save atomically, and emit `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED`.
- **Guard direct global chain writes & update all flat-ranking writers:**
  - `tammad/src/ipc/providers.rs:551–561`: keep `provider.routing.chain.set` / `.remove` working for scoped (`project`/`task_type`/`phase`) chains; once migrated, reject direct global role writes/removals through `chain.set`, `chain.remove`, and `provider.roles.set` with a clear error pointing to `provider.routing.set`.
  - `crates/tamma-providers/src/hub.rs:7208` (`offer_accounts_locked`): replace direct flat `roles::offer_accounts` mutations with `ModelRoutingConfig` auto-updates.
  - `apps/desktop/src/lib/settings/rolesPrompt.svelte.ts:166` (`useSuggested`): call `provider.routing.set`.
  - `crates/tamma-cli/src/unattended.rs:406` (`ranking --accept-suggested`): call `provider.routing.set` with `accept_suggested: true`.
- **IPC, Tauri ops & Governance (`crates/tammad/src/ipc/`):**
  - Add `provider.routing.get`, `provider.routing.set` (CAS on `expected_revision`), and `provider.routing.migration.dismiss` in `providers.rs`, `daemon_op_cases.rs`, and `daemon-ops.ts`.
  - Gate `"provider.routing.set"` and `"provider.routing.migration.dismiss"` as Desktop-session-only in `crates/tammad/src/ipc/governance.rs:324–328`.
  - Add the constrained `unattended_setup` exception for `"provider.routing.set"` at `crates/tammad/src/ipc/governance.rs:565` (allowing only `accept_suggested` / `role_models` + `expected_revision` with no `rules` or `role_policies`, matching `provider.roles.set`'s security boundary).
  - Add `PROVIDER_FAILOVER.MODEL_ROUTING.UPDATED` and `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED` events in `events.rs`.

## Acceptance Criteria

1. **D13-5.AC1 · Primary, secondary, tier & task-type restriction migration.** Migrating saved chains preserves `SwitchPolicy` in `role_policies`, preserves `ChainEntry.allow_roles`/`deny_roles` (including `task_type` filters) and explicit `tier` on `RoleModelEntry`, preserves scoped chains, and records adjusted secondary chains in `migration_notice`.
2. **D13-5.AC2 · Unserved vs unconfigured distinction.** Removing all serving accounts for a configured role keeps its `role_models` and `role_policies` intact and returns `ROLES.UNSERVED` (not `ROLES.NEEDS_RANKING`); restoring an account resumes routing with the original policy.
3. **D13-5.AC3 · All flat-ranking writers & direct global chain writes handled.** `hub.rs:offer_accounts_locked`, `rolesPrompt.svelte.ts`, and `tamma-cli/src/unattended.rs` all write through `ModelRoutingConfig`. Direct global writes/removals via `provider.routing.chain.set`/`.remove`/`provider.roles.set` after migration are rejected cleanly while scoped chains continue working.
4. **D13-5.AC4 · Desktop-only auth + working unattended CLI setup.** Non-Desktop / agent callers are refused on `provider.routing.set` and `provider.routing.migration.dismiss`; `tamma unattended ranking --accept-suggested` succeeds through the constrained unattended-setup exception (and attempting to pass `rules` or `role_policies` from unattended mode is refused).
5. **D13-5.AC5 · Idempotency, CAS & events.** Re-opening after migration + edits preserves edits; stale `expected_revision` returns conflict; updates emit `MODEL_ROUTING.UPDATED` and `CHAIN.UPDATED` with zero secrets or paths.

## Tests

- Migration & unserved state tests in `crates/tamma-providers/tests/model_routing_migration.rs`:
  - Legacy flat chains with differing secondary role (`security` vs `reviewer`), empty `model: ""`, `task_type` entry `deny_roles`, explicit `tier`, and a project-scoped chain migrate cleanly and idempotently.
  - Removing the only serving account yields `ROLES.UNSERVED` (not `NEEDS_RANKING`) and preserves `role_policies`; re-adding the account restores the derived chain with its policy intact.
  - Direct global `set_chain` / `remove_chain` refused after migration; project-scoped `set_chain` succeeds.
- Daemon RPC & governance tests in `crates/tammad/tests/provider_turns.rs` and `crates/tamma-cli/tests/unattended.rs`:
  - Non-Desktop caller rejected on `provider.routing.set` and `provider.routing.migration.dismiss`.
  - Unattended `provider.routing.set` with `accept_suggested: true` succeeds; unattended call attempting to alter `role_policies` / `rules` is rejected.
  - `apps/desktop/src-tauri` `cargo check --locked` and `daemon_op_cases` tests pass.
