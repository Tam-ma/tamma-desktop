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

- **Hub persistence, shared readiness predicate, durable scoped restrictions & switching sync (`crates/tamma-providers/src/hub.rs`, `chains.rs`):**
  - Add `routing: ModelRoutingConfig` to `HubState` (`#[serde(default)]`).
  - Recompute and materialize derived global `ProviderChain`s (with `canonical_model` and `effort` directly on each `ChainEntry`) on every routing update, account register/remove/enable/disable, and catalog refresh.
  - Introduce **one** shared `HubState::role_readiness(req) -> RoleReadiness` (`Ready | Unserved | Unconfigured`, honoring scoped overrides first and returning `Unconfigured` / `ROLES.NEEDS_RANKING` for unaccepted pre-fill until `routing.accepted == true` per `confirm-first`) and route ALL admission paths through it: `ranking_error` (`hub.rs:7054`), `missing_rankings` / `require_rankings` (`hub.rs:7410–7448`, Chat `orc.chat` via `tammad/src/ipc/providers.rs:69–88`), and `require_ready_for` (`hub.rs:7454–7485`, workflows & `brain.run.start` via `tammad/src/ipc/providers.rs:94–102`).
  - Update BOTH `chains::evaluate` (`chains.rs:618`) and `ProviderHub::turn_candidates` (`hub.rs:9437`) to read global `role_models` allow/deny restrictions from durable per-routing-role `routing.role_policies[canonical_role(role)]` (falling back to `chains.get("desktop-{role}")` only before migration), so scoped project chains and secondary routing roles (`security` vs `reviewer`) never lose their distinct global allow/deny rules when the global role is unserved.
  - Update `ProviderHub::set_switching` (`hub.rs:6985–6998`, called by `provider.routing.switching.set` / Desktop `daemon.svelte.ts:1934`) to atomically apply `SwitchingSettings` to **both** `chains` and every entry in durable `routing.role_policies` (including unserved roles, preserving `role_models` allow/deny rules).
- **Fresh-install initialization & one-time startup migration (`model_routing.rs` + `hub.rs`):**
  - Fresh installs (`!state.routing.migrated && state.chains.chains.is_empty()`): set `migrated = true` and `version = 1` immediately before pre-fill so a fresh install never migrates its own generated chains or marks roles customized on restart.
  - Upgrades (`!state.routing.migrated && !state.chains.chains.is_empty()`): inspect primary AND secondary routing chains across all `WORK_ROLES` (`implementer`/`debugger`/`repairer`/`devops`, `architect`/`planner`, `reviewer`/`security`, `researcher`/`analyst`/`triager`).
  - Derive `provider_accounts` (subscriptions before paid API keys for unlisted accounts), `third_party_providers`, and unique `role_models`; if a legacy entry has empty `model: ""`, resolve via `account.default_model` if set, else skip cleanly.
  - Migrate unambiguous effort suffixes (e.g., `claude-opus-5-5-high` → `RoleModelEntry.effort = Some(High)`).
  - Preserve model-level `RoleModelEntry` metadata (`tier`, `allow_roles`, `deny_roles`) and **distinct per-routing-role `SwitchPolicy`** (`routing.role_policies[routing_role]`, matching `roles.rs:295–305` so `security` keeps its own policy separate from `reviewer`, and `planner` separate from `architect`), unifying differing secondary model orders into the primary work role and listing adjusted roles in `migration_notice`.
  - Keep project-, task-, and phase-scoped chains untouched in `ChainConfig.chains`.
  - Mark migrated roles in `customized_roles`, set `migrated = true` and `accepted = true`, record `migration_notice` when secondary chains or entries were adjusted, save atomically, and emit `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED`.
- **Guard direct global chain writes & update all flat-ranking writers:**
  - `tammad/src/ipc/providers.rs:551–561`: keep `provider.routing.chain.set` / `.remove` working for scoped (`project`/`task_type`/`phase`) chains; once migrated, reject direct global role writes/removals through `chain.set`, `chain.remove`, and `provider.roles.set` with a clear error pointing to `provider.routing.set`.
  - `crates/tamma-providers/src/hub.rs:7208` (`offer_accounts_locked`): replace direct flat `roles::offer_accounts` mutations with `ModelRoutingConfig` auto-updates.
  - `apps/desktop/src/lib/settings/rolesPrompt.svelte.ts:166` (`useSuggested`): call `provider.routing.set`.
  - `crates/tamma-cli/src/unattended.rs:406` (`ranking --accept-suggested`): call `provider.routing.set` with `{"accept_suggested": true, "expected_revision": rev}`.
- **IPC, Tauri `DaemonOp` & Governance (`crates/tammad/src/ipc/`):**
  - Add `provider.routing.get`, `provider.routing.set` (requiring non-optional `expected_revision: u64` in `RoutingSetSpec` deserialization, rejecting any role with an empty `role_models[role]` per `empty-role: block`, and setting `routing.accepted = true` **only** when `accept_suggested: true` or `role_models` is written — reordering `provider_accounts`/`third_party_providers` alone keeps `accepted == false`), and `provider.routing.migration.dismiss` in `crates/tammad/src/ipc/providers.rs`, the production `DaemonOp` enum and `plan()` dispatch in `apps/desktop/src-tauri/src/daemon_ops.rs` (lines 254 & 2341), TypeScript `apps/desktop/src/lib/ipc/daemon-ops.ts`, and test cases in `apps/desktop/src-tauri/src/daemon_op_cases.rs`.
  - Gate `"provider.routing.set"` and `"provider.routing.migration.dismiss"` as Desktop-session-only in `crates/tammad/src/ipc/governance.rs:324–328`.
  - Add the strict `unattended_setup` exception for `"provider.routing.set"` at `crates/tammad/src/ipc/governance.rs:565` permitting **ONLY** `only_keys(raw, &["accept_suggested", "expected_revision"]) && field("accept_suggested") == Some(&Value::Bool(true)) && field("expected_revision").and_then(Value::as_u64).is_some()` (server-generated pre-fill only — never accepting `role_models`, `tier`, `allow_roles`, `deny_roles`, or `role_policies`, and requiring `expected_revision`).
  - Add `PROVIDER_FAILOVER.MODEL_ROUTING.UPDATED` and `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED` events in `events.rs`.

## Acceptance Criteria

1. **D13-5.AC1 · Primary, secondary, per-routing-role policy, effort & tier migration.** Migrating saved chains preserves distinct per-routing-role `SwitchPolicy` / `role_models` in `role_policies[routing_role]` (`security` vs `reviewer`, `planner` vs `architect`), migrates unambiguous effort suffixes into `RoleModelEntry.effort`, preserves model-level `RoleModelEntry` metadata, preserves scoped chains, sets `accepted = true`, and records adjustments in `migration_notice`.
2. **D13-5.AC2 · Fresh install stability, confirm-first readiness, empty-role rejection, durable scoped restrictions & switching sync.** A fresh install initializes `migrated = true` and `accepted = false` before pre-fill so reopening `ProviderHub` never migrates its own generated chains or marks roles customized; `role_readiness` returns `Unconfigured` (`ROLES.NEEDS_RANKING`) until the user accepts or saves (`confirm-first`). `provider.routing.set` rejects saving an empty `role_models[role]` (`empty-role: block`). `ranking_error`, `missing_rankings` / `require_rankings` (`orc.chat`), and `require_ready_for` (workflows & `brain.run.start`) all use `role_readiness`, honoring scoped overrides first and returning `ROLES.UNSERVED` (not `NEEDS_RANKING`) for accepted configured-but-unserved roles. Project-scoped overrides still enforce each routing role's global `role_models` allow/deny rules via durable `routing.role_policies[canonical_role(role)]` (`chains.rs:618`, `hub.rs:9437`) even when the global role is unserved. `provider.routing.switching.set` atomically updates durable `routing.role_policies` (including unserved roles) so switching settings never revert on later catalog refresh.
3. **D13-5.AC3 · All flat-ranking writers & direct global chain writes handled.** `hub.rs:offer_accounts_locked`, `rolesPrompt.svelte.ts`, and `tamma-cli/src/unattended.rs` all write through `ModelRoutingConfig`. Direct global writes/removals via `provider.routing.chain.set`/`.remove`/`provider.roles.set` after migration are rejected cleanly while scoped chains continue working.
4. **D13-5.AC4 · Desktop-only auth + strict unattended CLI exception.** Non-Desktop / agent callers are refused on `provider.routing.set` and `provider.routing.migration.dismiss`; `tamma unattended ranking --accept-suggested` succeeds with `{"accept_suggested": true, "expected_revision": <u64>}` only; missing `expected_revision` or any unattended payload carrying `role_models`, `tier`, `allow_roles`, `deny_roles`, `rules`, or `role_policies` is refused.
5. **D13-5.AC5 · Idempotency, CAS, production Tauri ops & events.** Re-opening after migration + edits preserves edits; stale `expected_revision` returns conflict; updates emit `MODEL_ROUTING.UPDATED` and `CHAIN.UPDATED` with zero secrets or paths; `daemon_ops.rs` production enum/dispatch and `daemon_op_cases.rs` pass.

## Tests

- Migration, fresh-install, readiness & switching tests in `crates/tamma-providers/tests/model_routing_migration.rs`:
  - **Fresh install reopen & confirm-first test:** open fresh `ProviderHub` → pre-fill → drop & reopen → assert `migrated == true`, `accepted == false`, `customized_roles.is_empty()`, `role_readiness` returns `Unconfigured` (`ROLES.NEEDS_RANKING`) until accepted, reordering `provider_accounts` / `third_party_providers` alone leaves `accepted == false`, clicking `accept_suggested: true` sets `accepted == true` while keeping `customized_roles.is_empty()`, and later catalog refresh still updates uncustomized roles.
  - **Empty-role save rejection test:** `provider.routing.set` rejects any payload setting `role_models[role]` to an empty list (`empty-role: block`).
  - **Secondary routing-role policy test:** legacy `security` chain with stricter `role_models` deny rule than `reviewer` preserves both distinct policies in `role_policies["security"]` and `role_policies["reviewer"]`, enforced even when unserved or overridden by a project chain.
  - Legacy flat chains with differing secondary role order, unambiguous `-high` effort migration, explicit `tier`, and a project-scoped chain migrate cleanly without duplicates and idempotently.
  - Removing the only serving account causes `ranking_error`, `require_rankings`, and `require_ready_for` to all return `ROLES.UNSERVED` (not `NEEDS_RANKING`), while a project-scoped override still returns `Ready` AND still enforces the routing role's global `deny` rules via durable `role_policies` (`chains.rs:618`, `hub.rs:9437`).
  - Calling `set_switching` updates `routing.role_policies` (including an unserved role) and survives a subsequent catalog refresh without reverting.
  - Direct global `set_chain` / `remove_chain` refused after migration; project-scoped `set_chain` succeeds.
- Daemon RPC & governance tests in `crates/tammad/tests/provider_turns.rs` and `crates/tamma-cli/tests/unattended.rs`:
  - Non-Desktop caller rejected on `provider.routing.set` and `provider.routing.migration.dismiss`.
  - Unattended `provider.routing.set` with `{"accept_suggested": true, "expected_revision": <u64>}` succeeds; missing `expected_revision` or passing `role_models` (with or without `tier`/`allow_roles`/`deny_roles`) or `role_policies` is rejected.
  - `apps/desktop/src-tauri` `cargo check --locked` and `daemon_ops.rs` / `daemon_op_cases.rs` tests pass.
