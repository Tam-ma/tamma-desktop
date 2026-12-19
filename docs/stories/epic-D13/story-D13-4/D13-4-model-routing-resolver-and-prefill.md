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

- New pure module `crates/tamma-providers/src/model_routing.rs` + `ChainEntry` metadata (`chains.rs`):
  - Extend `ChainEntry` with optional `canonical_model: Option<String>` and `effort: Option<ReasoningEffort>` directly **on each entry** (never parallel position-indexed vectors, so reordering and pin insertion preserve metadata).
  - `ModelRoutingConfig` (`accepted`, `role_models`, durable per-routing-role `role_policies`, `customized_roles`, `provider_accounts`, `third_party_providers`, `migration_notice`) and `RoleModelEntry` (carrying `canonical_model`, optional `effort: Option<ReasoningEffort>`, and optional model-wide `tier`, `allow_roles`, `deny_roles`).
  - Pure resolver `resolve_role_chain(role, routing, registry, pricing, default_policy) -> ResolvedRoleChain` (deduplicating `role_models` by canonical slug so duplicate `(instance_id, model)` pairs can never violate `chains.rs:353–358`, ordering unlisted accounts with subscriptions before paid API keys, selecting matching Antigravity effort-suffixed wire IDs via `select_provider_variant(candidates, entry.effort)`, and attaching `canonical_model` & `effort` directly on each `ChainEntry`).
  - Update `ChainConfig::tier_of` (`chains.rs:290–297`) and `ChainConfig::upsert` (`chains.rs:372–380`) so `ModelTier.models` matches by canonical model slug in addition to exact wire ID (so `claude-opus-5-5`, `claude-opus-5-5-high`, and `opencode/claude-opus-5-5` share one compatible tier).
  - Validate that every saved `role_models[role]` is non-empty (`empty-role: block`) and respect `chains.rs:335` bounds (1–64 entries): cap >64 entries with `RoutingWarning::ChainTruncated`, and return `chain: None` + `RoutingWarning::RoleUnserved` when a non-empty configured role currently has 0 served entries (keeping `role_policies` durable).
  - Pure pre-fill `prefill_routing(registry, signed_in_ids, pricing, table) -> ModelRoutingConfig` reading active, enabled, signed-in subscription accounts AND active paid API key accounts (excluding project-restricted accounts from global pre-fill, plus signed-in Claude `Builtin`), seeding `provider_accounts` and `third_party_providers` with **subscriptions before paid API keys** and leaving `accepted = false` until the user confirms once (`confirm-first`). Never include weak or unauthenticated accounts.
  - Pure update helpers for account register, catalog refresh (updates **uncustomized** roles only; never modifies `customized_roles`), account enable/disable, and account removal.
- Extend `sanitize_catalog` (from D13-2) to include `ModelRoutingConfig.role_models` in its high-priority set before the 500-model cap.

## Acceptance Criteria

1. **D13-4.AC1 · Native accounts before third-party providers (grouped by provider) & effort wire selection.** With Claude `[claude, claude-msd, claude-Hamza]`, Antigravity (serves Opus `-low/-medium/-high` & Neon `-medium/-high`), and two OpenCode accounts `[opencode-1, opencode-2]` (serving Opus & Neon), `third_party_providers = ["antigravity", "opencode"]`, and role models `[Opus (High), Neon (Medium)]`:
   - Opus (High) resolves to: `claude (claude-opus-5-5) → claude-msd → claude-Hamza → antigravity (claude-opus-5-5-high) → opencode-1 (opencode/claude-opus-5-5) → opencode-2 (opencode/claude-opus-5-5)`, each `ChainEntry` carrying `canonical_model = Some("claude-opus-5-5")` and `effort = Some(High)`.
   - Neon (Medium) resolves to: `antigravity (gemini-4-neon-medium) → opencode-1 (opencode/gemini-4-neon) → opencode-2 (opencode/gemini-4-neon)` (Antigravity not repeated), each `ChainEntry` carrying `canonical_model = Some("gemini-4-neon")` and `effort = Some(Medium)`.
   - When a role asks for `Opus (Max)` and Antigravity only offers `-low/-medium/-high`, Antigravity resolves to `claude-opus-5-5-high` (highest supported at or below `Max`).
2. **D13-4.AC2 · Unserved models, non-empty role validation, canonical tiers & 1–64 bounds.** Saving an empty `role_models[role]` list is rejected (`empty-role: block`). A ranked model offered by zero enabled accounts is omitted from `entries` with `RoutingWarning::ModelUnserved`. A non-empty configured role with zero served models returns `chain: None` + `RoutingWarning::RoleUnserved` while keeping `role_policies` intact. A derived chain with >64 entries truncates to 64 with `RoutingWarning::ChainTruncated`. Model-level `RoleModelEntry` fields apply cleanly without duplicating `(instance_id, model)` entries (`chains.rs:353–358`), and `ModelTier.models` matches across equivalent wire IDs (`chains.rs:372–380`).
3. **D13-4.AC3 · Pre-fill uses verified active accounts (paid API keys after subscriptions) and requires confirmation.** Active paid API key accounts are included and ordered **after** subscriptions (`paid-after-subs`); project-restricted, unauthenticated, disabled, `Failed`/`Unsupported` catalogs, and weak/local models are excluded from global pre-fill. `prefill_routing` leaves `accepted = false` (`confirm-first`).
4. **D13-4.AC4 · Auto-updates respect user customizations.** Adding a provider or refreshing its catalog updates `provider_accounts`, `third_party_providers` (when hybrid/multi-vendor), computed model breakdowns, and uncustomized roles — without modifying any role in `customized_roles`.
5. **D13-4.AC5 · Removing or disabling a provider.** Computed chains update immediately; newly unserved models remain in `role_models` with a visible `ModelUnserved` warning.

## Tests

- Pure unit tests in `crates/tamma-providers/tests/model_routing.rs`:
  - Full Opus (High) + Neon (Medium) walkthrough with 3 Claude accounts, Antigravity (effort-suffixed wire IDs including `Max` → `-high` fallback), and 2 OpenCode accounts in one third-party provider slot.
  - Empty role list rejected, unserved single model warning, all-models-unserved (`chain: None` with durable policy), >64-entry truncation warning, no duplicate `(instance_id, model)` entries, and canonical tier validation across `claude-opus-5-5` / `claude-opus-5-5-high` / `opencode/claude-opus-5-5`.
  - Pre-fill includes active paid API key accounts ordered after subscriptions, leaves `accepted = false`, excludes project-restricted, unauthenticated, disabled, failed-discovery, and weak/local accounts, and includes signed-in Claude `Builtin` and verified `Live` accounts.
  - Adding a provider updates uncustomized roles and computed chains, while leaving customized roles untouched.
  - Removing or disabling a provider updates computed chains and surfaces warnings.
