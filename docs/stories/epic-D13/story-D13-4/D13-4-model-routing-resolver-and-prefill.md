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
  - `ModelRoutingConfig` (`role_models`, durable per-routing-role `role_policies`, variant-keyed `legacy_entry_overrides` with `excluded: bool`, `customized_roles`, `provider_accounts`, `third_party_providers`, `migration_notice`) and `RoleModelEntry` (carrying `canonical_model`, optional `effort: Option<ReasoningEffort>`, and optional model-wide `tier`, `allow_roles`, `deny_roles`).
  - Pure resolver `resolve_role_chain(role, routing, registry, pricing, default_policy) -> ResolvedRoleChain` (deduplicating `role_models` by canonical slug so duplicate `(instance_id, model)` pairs can never violate `chains.rs:353–358`, selecting matching Antigravity effort-suffixed wire IDs via `select_provider_variant(candidates, entry.effort)`, attaching `canonical_model` & `effort` directly on each `ChainEntry`, omitting entries marked `excluded: true`, and merging variant-keyed `legacy_entry_overrides`).
  - Update `ChainConfig::tier_of` (`chains.rs:290–297`) and `ChainConfig::upsert` (`chains.rs:372–380`) so `ModelTier.models` matches by canonical model slug in addition to exact wire ID (so `claude-opus-5-5`, `claude-opus-5-5-high`, and `opencode/claude-opus-5-5` share one compatible tier).
  - Respect `chains.rs:335` bounds (1–64 entries): cap >64 entries with `RoutingWarning::ChainTruncated`, and return `chain: None` + `RoutingWarning::RoleUnserved` when 0 entries are served (keeping `role_policies` durable).
  - Pure pre-fill `prefill_routing(registry, signed_in_ids, pricing, table) -> ModelRoutingConfig` reading **only** active, enabled, signed-in accounts' verified catalogs (plus signed-in Claude `Builtin`), never weak or unauthenticated accounts.
  - Pure update helpers for account register, catalog refresh (updates **uncustomized** roles only; never modifies `customized_roles`), account enable/disable, and account removal.
- Extend `sanitize_catalog` (from D13-2) to include `ModelRoutingConfig.role_models` in its high-priority set before the 500-model cap.

## Acceptance Criteria

1. **D13-4.AC1 · Native accounts before third-party providers (grouped by provider) & effort wire selection.** With Claude `[claude, claude-msd, claude-Hamza]`, Antigravity (serves Opus `-low/-medium/-high` & Neon `-medium/-high`), and two OpenCode accounts `[opencode-1, opencode-2]` (serving Opus & Neon), `third_party_providers = ["antigravity", "opencode"]`, and role models `[Opus (High), Neon (Medium)]`:
   - Opus (High) resolves to: `claude (claude-opus-5-5) → claude-msd → claude-Hamza → antigravity (claude-opus-5-5-high) → opencode-1 (opencode/claude-opus-5-5) → opencode-2 (opencode/claude-opus-5-5)`, each `ChainEntry` carrying `canonical_model = Some("claude-opus-5-5")` and `effort = Some(High)`.
   - Neon (Medium) resolves to: `antigravity (gemini-4-neon-medium) → opencode-1 (opencode/gemini-4-neon) → opencode-2 (opencode/gemini-4-neon)` (Antigravity not repeated), each `ChainEntry` carrying `canonical_model = Some("gemini-4-neon")` and `effort = Some(Medium)`.
   - When a role asks for `Opus (Max)` and Antigravity only offers `-low/-medium/-high`, Antigravity resolves to `claude-opus-5-5-high` (highest supported at or below `Max`).
2. **D13-4.AC2 · Unserved models, entry overrides, canonical tiers & 1–64 bounds.** A ranked model offered by zero enabled accounts is omitted from `entries` with `RoutingWarning::ModelUnserved`. A role with zero served models returns `chain: None` + `RoutingWarning::RoleUnserved` while keeping `role_policies` intact. A derived chain with >64 entries truncates to 64 with `RoutingWarning::ChainTruncated`. Per-account `legacy_entry_overrides` apply cleanly without duplicating `(instance_id, model)` entries (`chains.rs:353–358`), and `ModelTier.models` matches across equivalent wire IDs (`chains.rs:372–380`).
3. **D13-4.AC3 · Pre-fill uses verified, active, signed-in accounts only.** Unauthenticated accounts, disabled accounts, `Failed`/`Unsupported` catalogs, and weak/local models are excluded from pre-fill.
4. **D13-4.AC4 · Auto-updates respect user customizations.** Adding a provider or refreshing its catalog updates `provider_accounts`, `third_party_providers` (when hybrid/multi-vendor), computed model breakdowns, and uncustomized roles — without modifying any role in `customized_roles`.
5. **D13-4.AC5 · Removing or disabling a provider.** Computed chains update immediately; newly unserved models remain in `role_models` with a visible `ModelUnserved` warning.

## Tests

- Pure unit tests in `crates/tamma-providers/tests/model_routing.rs`:
  - Full Opus (High) + Neon (Medium) walkthrough with 3 Claude accounts, Antigravity (effort-suffixed wire IDs including `Max` → `-high` fallback), and 2 OpenCode accounts in one third-party provider slot.
  - Unserved single model warning, all-models-unserved (`chain: None` with durable policy), >64-entry truncation warning, per-account `legacy_entry_overrides` without duplicate entries, and canonical tier validation across `claude-opus-5-5` / `claude-opus-5-5-high` / `opencode/claude-opus-5-5`.
  - Pre-fill excludes unauthenticated, disabled, failed-discovery, and weak/local accounts; includes signed-in Claude `Builtin` and verified `Live` accounts.
  - Adding a provider updates uncustomized roles and computed chains, while leaving customized roles untouched.
  - Removing or disabling a provider updates computed chains and surfaces warnings.
