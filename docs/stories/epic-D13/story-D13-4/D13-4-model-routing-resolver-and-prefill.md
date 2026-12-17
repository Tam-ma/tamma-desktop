# Story D13-4: Model Routing Data Shape, Pure Resolver & Pre-Fill

**Status:** drafted  
**Priority:** P0  
**PR:** PR B — Routing  
**Architecture:** [MODEL-ROUTING.md §4–6](../../../architecture/MODEL-ROUTING.md#4-data-shape-and-storage)

## User Story

As a **user with multiple native accounts and third-party providers**,  
I want to set my model order per role, account order per company, and third-party provider order once,  
So that Tamma computes the exact fallback chain automatically and keeps it updated as providers change.

## Scope

- New pure module `crates/tamma-providers/src/model_routing.rs`:
  - `ModelRoutingConfig`, `RoleModelEntry`, `ResolvedRoleChain`, `ModelAccountBreakdown`, `RoutingWarning`.
  - Pure resolver `resolve_role_chain(role, routing, registry, pricing, policy) -> ResolvedRoleChain`.
  - Pure pre-fill `prefill_routing(registry, pricing, table) -> ModelRoutingConfig` using discovered catalogs and `roles/suggestions.json` (never pre-filling unoffered or weak models; preserving reviewer independence).
  - Pure update functions for provider add, provider remove, account enable/disable, and catalog refresh (respecting `role_model_offers` so user-removed models are never re-added).
- Keep runtime failover (`chains::evaluate`, `ProviderHub::select`, same-company subscription guard, weak-model guard, context-window check, reviewer independence) consuming the derived `ProviderChain` directly.

## Acceptance Criteria

1. **D13-4.AC1 · Native before third-party.** For `Opus 5.5` with Claude accounts `[claude, claude-msd, claude-Hamza]`, Antigravity (serves Opus & Neon), and OpenCode (serves Opus & Neon), with third-party order `[antigravity, opencode]`, the resolver outputs:
   - Opus: `claude → claude-msd → claude-Hamza → antigravity (claude-opus-5-5-high) → opencode (opencode/claude-opus-5-5)`
   - Neon: `antigravity (gemini-4-neon-high) → opencode (opencode/gemini-4-neon)` (Antigravity not repeated).
2. **D13-4.AC2 · Quota failover order.** Running `chains::evaluate` on the derived chain: when `claude` hits quota, work moves to `claude-msd` (next native), then `claude-Hamza`, then `antigravity` (third-party for Opus), then `opencode`, and only then to the next model in the role (`gemini-4-neon`).
3. **D13-4.AC3 · Unserved model warning.** If a role lists a model offered by zero enabled accounts, that model is dropped from `ProviderChain.entries` and returned in `ResolvedRoleChain.warnings` with a clear reason (`NoProviderOffers`, `AllServingAccountsDisabled`, or `DiscoveryFailed`).
4. **D13-4.AC4 · Pre-fill from discovered models only.** Pre-filling a fresh setup populates roles using only models present in configured accounts' catalogs, matching `roles/suggestions.json`, excluding weak models, and picking an independent vendor first for `reviewer` when available.
5. **D13-4.AC5 · Automatic updates respect user edits.** Adding a provider places it into its company group (and third-party list when it serves another vendor's models) and updates derived chains. Removing a provider updates derived chains and emits warnings for newly unserved models. Models explicitly removed from a role by the user are not re-added on later refreshes.

## Tests

- Pure unit & integration tests in `crates/tamma-providers/tests/model_routing.rs`:
  - Full Opus + Neon walkthrough matching the owner's example verbatim.
  - Quota-out failover test: native #1 exhausted → native #2 → native #3 → third-party #1 → third-party #2 → next model in role.
  - Same-company subscription guard preserved across native accounts in the derived chain.
  - Model offered by nobody dropped from chain entries with visible `RoutingWarning::ModelUnserved`.
  - Pre-fill with 1 provider, 3 native accounts + 2 third-party providers, and local-only/weak models excluded.
  - Adding a new provider updates company list, third-party list (when hybrid/multi-vendor), and derived chains.
  - Removing or disabling a provider updates derived chains and surfaces unserved warning.
  - User-removed model stays removed across subsequent catalog refreshes.
