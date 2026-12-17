# Story D13-4: Model Routing Data Shape, Pure Resolver & Pre-Fill

**Status:** drafted  
**Priority:** P0  
**PR:** PR B — Routing  
**Architecture:** [MODEL-ROUTING.md §4, §5.1, §6](../../../architecture/MODEL-ROUTING.md#4-data-shape-and-storage)

## User Story

As a **user with multiple native accounts and third-party providers**,  
I want to set model order per role, account order inside each company/provider, and third-party provider order once,  
So that Tamma derives each role's account chain cleanly and pre-fills defaults from verified models.

## Scope

- New pure module `crates/tamma-providers/src/model_routing.rs`:
  - `ModelRoutingConfig` (`role_models`, `customized_roles`, `provider_accounts`, `third_party_providers`, `migration_notice`).
  - Pure resolver `resolve_role_chain(role, routing, registry, pricing, policy) -> ResolvedRoleChain`.
  - Respect `chains.rs:335` bounds (1–64 entries): cap >64 entries with `RoutingWarning::ChainTruncated`, and return `chain: None` + `RoutingWarning::RoleUnserved` when 0 entries are served.
  - Pure pre-fill `prefill_routing(registry, signed_in_ids, pricing, table) -> ModelRoutingConfig` reading **only** active, enabled, signed-in accounts' verified catalogs (plus signed-in Claude `Builtin`), never weak or unauthenticated accounts.
  - Pure update helpers for account register, catalog refresh (updates **uncustomized** roles only; never modifies `customized_roles`), account enable/disable, and account removal.

## Acceptance Criteria

1. **D13-4.AC1 · Native accounts before third-party providers (grouped by provider).** With Claude `[claude, claude-msd, claude-Hamza]`, Antigravity (serves Opus & Neon), and two OpenCode accounts `[opencode-1, opencode-2]` (serving Opus & Neon), and `third_party_providers = ["antigravity", "opencode"]`:
   - Opus resolves to: `claude → claude-msd → claude-Hamza → antigravity (claude-opus-5-5-high) → opencode-1 (opencode/claude-opus-5-5) → opencode-2 (opencode/claude-opus-5-5)`.
   - Neon resolves to: `antigravity (gemini-4-neon-high) → opencode-1 (opencode/gemini-4-neon) → opencode-2 (opencode/gemini-4-neon)` (Antigravity not repeated).
2. **D13-4.AC2 · Unserved model & chain bounds.** A ranked model offered by zero enabled accounts is omitted from `entries` with `RoutingWarning::ModelUnserved`. A role with zero served models returns `chain: None` + `RoutingWarning::RoleUnserved`. A derived chain with >64 entries truncates cleanly to 64 with `RoutingWarning::ChainTruncated`.
3. **D13-4.AC3 · Pre-fill uses verified, active, signed-in accounts only.** Unauthenticated accounts, disabled accounts, `Failed`/`Unsupported` catalogs, and weak/local models are excluded from pre-fill.
4. **D13-4.AC4 · Auto-updates respect user customizations.** Adding a provider or refreshing its catalog updates `provider_accounts`, `third_party_providers` (when hybrid/multi-vendor), computed model breakdowns, and uncustomized roles — without modifying any role in `customized_roles`.
5. **D13-4.AC5 · Removing or disabling a provider.** Computed chains update immediately; newly unserved models remain in `role_models` with a visible `ModelUnserved` warning.

## Tests

- Pure unit tests in `crates/tamma-providers/tests/model_routing.rs`:
  - Full Opus + Neon walkthrough with 3 Claude accounts, Antigravity, and 2 OpenCode accounts in one third-party provider slot.
  - Unserved single model warning, all-models-unserved (`chain: None`), and >64-entry truncation warning.
  - Pre-fill excludes unauthenticated, disabled, failed-discovery, and weak/local accounts; includes signed-in Claude `Builtin` and verified `Live` accounts.
  - Adding a provider updates uncustomized roles and computed chains, while leaving customized roles untouched.
  - Removing or disabling a provider updates computed chains and surfaces warnings.
