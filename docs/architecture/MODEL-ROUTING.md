# Model Routing — Architecture & Design

**Status:** Proposed design (pending owner review)  
**Owner:** Epic D13  
**Related:** [Product spec](../spec/MODEL-ROUTING.md) · [Multi-account providers & failover](./MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md) · [Epic D13 plan](../stories/epic-D13/README.md)

## 1. Overview

TammaDesktop's turn admission and failover use a flat `ProviderChain` (`Vec<ChainEntry>` of `(instance_id, model)` pairs) in [`crates/tamma-providers/src/chains.rs`](../../crates/tamma-providers/src/chains.rs).

We replace hand-edited flat global role chains with `ModelRoutingConfig`, which stores three short lists:

1. **Role model order:** `role -> [RoleModelEntry]` (unique canonical models + optional effort level in the UI; optional migrated entry filters/tiers preserved internally).
2. **Native company & provider account orders:** `provider_group -> [ProviderInstanceId]` (one ordered list per native company, plus an ordered account list inside each third-party provider).
3. **Third-party provider order:** `[ThirdPartyProviderKey]` (ordered by **provider**, not individual account; hybrid providers such as Antigravity belong to their native company group for their own models and to `third_party_providers` for other companies' models they verify).

A pure resolver derives the flat `ProviderChain` (plus warnings and per-model breakdowns) from these three lists and each account's **verified** model catalog.

**Runtime changes required:** Deriving a flat `ProviderChain` alone is not enough. Seven targeted runtime updates are required in `tamma-providers` and `tammad`:
- **`chains.rs` (`ChainEntry`) & `hub.rs` (`resolve_turn_chain_standing` at `:3130`, pins at `:3255`):** Carry `canonical_model` and `effort` directly **on each `ChainEntry`** (deriving `canonical_model` on pinned/legacy entries) rather than parallel position-indexed vectors, so reordering and pin insertion never misalign metadata.
- **`hub.rs` (`preferred()` at `:3019–3064`, `too_small` at `:3444–3458`, `advance` at `:3510–3524`):** Keep same-company subscription grouping, `ContextTooSmall` sibling suppression, and recovered-sibling advancement **within each canonical model slice**, never across models.
- **`hub/model_size.rs` (`:187–198`):** Enforce role model-order precedence when Jev P3 model sizing applies, so it never silently swaps to an unranked model.
- **`chains.rs` (`tier_of` at `:290–297`, `upsert` at `:372–380`, `studio_policy` at `:618`) & `hub.rs` (`:9437`):** Match `ModelTier.models` by canonical model slug across equivalent wire IDs, and read global role restrictions from durable `role_policies` so scoped chains never lose global allow/deny rules when a global role is unserved.
- **`hub.rs` (`StateOracle::context_needed` at `:1439, 3310`) & `roles.rs:656`:** Do not treat auto-derived `(account, model)` pairs as explicitly hand-picked pairs that bypass context-window checks or weak-model standing.
- **`roles.rs` (`class_of` at `:606–619`, `reviewer_order` at `:801–841`):** Judge reviewer independence by canonical model and model vendor (not `driver.vendor()`), and do not synthesize unranked models from `account.models`.
- **`hub.rs` per-attempt effort resolution (before `chains::evaluate` and before `check_turn_options` at `:8776`) & `tammad/src/ipc/governance.rs` (`:324–328`, `:565–579`):** Resolve effective effort per attempt before eligibility/quota/option checks (updating Antigravity wire IDs for per-turn overrides), use only verified per-model effort capabilities, gate mutating routing RPCs as Desktop-only, and enforce the strict `accept_suggested: true` + required `expected_revision` unattended exception.

```text
  Verified per-account catalogs (refreshed on add / login / startup / 5m schedule)
          │
          ▼
  Canonical Model Index   (exact-ID first; vendor + family + version; variant separated)
          │
          ├── Role model order             (role ──▶ [canonical_slug])
          ├── Company/provider accounts    (company/provider ──▶ [instance_id])
          └── Third-party provider order   ([provider_key])
          │
          ▼  (pure function: resolve_role_chain; bounded 1..=64, durable role_policies)
  Derived ProviderChain + Vec<RoutingWarning> + Vec<ModelAccountBreakdown>
          │
          ▼  (updated hub.rs model-first preferred()/advance, model_size, context checks & canonical reviewer independence)
  chains::evaluate ──▶ ProviderHub::select ──▶ failover / handoff / turn dispatch
```

---

## 2. Canonical Model Identity and Mapping Table

### 2.1 Data Model (`crates/tamma-providers/src/canonical_model.rs`)

```rust
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CanonicalModelId {
    /// Owning model vendor / native company ("anthropic", "openai", "google", "moonshot", "zhipu", "local", ...).
    pub vendor: String,
    /// Model family within the vendor (e.g. "claude-opus", "gpt-sol", "gemini-neon", "kimi-k").
    pub family: String,
    /// Normalized version string when present (e.g. "5.5", "6.2", "4", "3.1-pro").
    pub version: Option<String>,
    /// Stable canonical key used in storage, UI, and lookup:
    /// - Shipped table model: exact table `model` (e.g. "claude-opus-5-5", "gpt-5.1-codex-max").
    /// - Local model: always namespaced "local:<normalized_base>" (e.g. "local:qwen2.5:7b").
    /// - Unknown hosted model: namespaced "<vendor>:<normalized_base>" (e.g. "deepseek:deepseek-r2").
    pub slug: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelVariant {
    /// Effort suffix when encoded in the provider wire ID ("minimal" | "low" | "medium" | "high" | "xhigh" | "max").
    pub effort: Option<String>,
    /// Context window tag stripped from brackets (e.g. "1m" from "[1m]").
    pub context_tag: Option<String>,
    /// Release date suffix stripped during normalization (e.g. "20250929", "2026-09-01").
    pub release_date: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedModel {
    pub canonical: CanonicalModelId,
    pub variant: ModelVariant,
    /// Exact provider-native ID sent to the driver on turn dispatch.
    pub provider_id: String,
}
```

### 2.2 Normalization Pipeline (Exact-ID First; Never Merge Distinct Priced Models)

Signature: `parse_model(raw_id: &str, account: &ProviderInstance, pricing: &Pricing) -> ParsedModel` (takes `&ProviderInstance` so `suggestions::local_endpoint(account)` — `suggestions.rs:452` — checks both `DriverFamily::LocalInference` and loopback/private `config.base_url` hosts).

1. **Preserve `provider_id`** = `raw_id.trim()`. Lowercase a working copy.
2. **Local endpoint short-circuit (`suggestions::local_endpoint(account)`):**
   If the account talks to Ollama, LM Studio, or a loopback/private `config.base_url`, or if the raw ID has a `LOCAL_PREFIXES` prefix (`ollama/`, `lmstudio/`, `vllm/`, `mlx/`, …):
   - Strip only the local runtime prefix (`ollama/`).
   - Return `vendor = "local"`, `family = base`, `version = None`, `slug = format!("local:{base}")`.
   - A local `claude-opus-5-5` becomes `local:claude-opus-5-5` and never collides with Anthropic's `claude-opus-5-5`.
3. **Strip context bracket tag (`[1m]`):** capture into `variant.context_tag`.
4. **Strip provider routing prefix:** split on last `/` (e.g. `opencode/claude-opus-5-5` → prefix `opencode`, `base = "claude-opus-5-5"`; `openrouter/anthropic/claude-opus-5-5` → vendor hint `anthropic`, `base = "claude-opus-5-5"`).
5. **Exact-ID / alias match FIRST (before stripping ANY suffix):**
   Look up `base` directly in `pricing.table().models` (exact `model` or `aliases`, matching `pricing.rs:281` `lookup_base`).
   - If matched, STOP stripping. Distinct priced models like `gpt-5.1-codex` vs `gpt-5.1-codex-max` (`prices.json:71–72`), `gpt-5-chat-latest` (`prices.json:63`), and `kimi-k3.1-pro-highspeed` (`prices.json:173`) are never merged.
6. **Date / `-latest` stripping + re-lookup:**
   If step 5 missed, strip trailing `-YYYYMMDD`, `-YYYY-MM-DD`, or `-latest` into `variant.release_date` and re-check the table.
7. **Effort suffix stripping + re-lookup:**
   If step 6 missed, check trailing effort suffixes (`-xhigh`, `-high`, `-medium`, `-low`, `-minimal`; and `-max` only when the remaining stem matches a known table model). Store into `variant.effort` and re-check the table.
8. **Build `CanonicalModelId`:**
   - **Matched in table:** `vendor = row.provider`, `slug = row.model`, `(family, version)` from structured rules (`claude-<tier>-<ver>`, `gpt-<ver>-<line>`, `gemini-<ver>-<line>`, `kimi-k<ver>`, `glm-<ver>`, fallback `family = row.model, version = None`).
   - **Not in table (unknown hosted model):** infer `vendor` from known hosted prefix (`anthropic/`, `openai/`, `google/`, `moonshotai/`, `zhipu/`, `deepseek/`, …) else `account.driver.vendor()`. Use namespaced `slug = format!("{vendor}:{base}")` so unknown models from different vendors never collide.

### 2.3 Mapping Table

| Driver | Raw Wire ID | Canonical `slug` | `vendor` | `family` | `version` | Extracted `variant` |
|---|---|---|---|---|---|---|
| `ClaudeAgent` | `claude-opus-5-5` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | none |
| `ClaudeAgent` | `opus` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | none (alias) |
| `ClaudeAgent` | `claude-opus-5-5[1m]` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | `context_tag: 1m` |
| `AnthropicApi` | `claude-opus-5-5-20260801` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | `release_date: 20260801` |
| `Antigravity` | `claude-opus-5-5-high` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | `effort: high` |
| `Antigravity` | `claude-opus-5-5-medium` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | `effort: medium` |
| `Antigravity` | `gemini-4-neon-high` | `gemini-4-neon` | `google` | `gemini-neon` | `4` | `effort: high` |
| `Codex` | `gpt-6.2-astra` | `gpt-6.2-astra` | `openai` | `gpt-astra` | `6.2` | none |
| `Codex` | `gpt-5.1-codex` | `gpt-5.1-codex` | `openai` | `gpt-codex` | `5.1` | none (exact) |
| `Codex` | `gpt-5.1-codex-max` | `gpt-5.1-codex-max` | `openai` | `gpt-codex-max` | `5.1` | none (exact; not merged) |
| `OpenCode` | `opencode/claude-opus-5-5` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | none |
| `OpenRouter` | `anthropic/claude-opus-5-5` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | none |
| `AcpRegistry(kimi-code)` | `kimi-code/k3.1-pro` | `kimi-k3.1-pro` | `moonshot` | `kimi-k` | `3.1-pro` | none |
| `AcpRegistry(glm-acp-agent)` | `glm-4.7` / `zhipu/glm-4.7` | `glm-4.7` | `zhipu` | `glm` | `4.7` | none |
| `Ollama` | `qwen2.5:7b` | `local:qwen2.5:7b` | `local` | `qwen2.5:7b` | none | none |
| `OpenAiApi` (`base_url: http://127.0.0.1:8000`) | `claude-opus-5-5` | `local:claude-opus-5-5` | `local` | `claude-opus-5-5` | none | none |
| `OpenRouter` (unlisted) | `deepseek/deepseek-r2` | `deepseek:deepseek-r2` | `deepseek` | `deepseek-r2` | none | none |

### 2.4 Selecting a Provider Wire ID When Multiple Variants Match

Signature: `select_provider_variant(candidates: &[ParsedModel], requested_effort: Option<ReasoningEffort>) -> Option<&ParsedModel>`

When one account offers multiple wire IDs for the same canonical model (for example, Antigravity lists `claude-opus-5-5-low`, `claude-opus-5-5-medium`, `claude-opus-5-5-high`, or Claude Code lists `opus` and `claude-opus-5-5`):
1. If `requested_effort` is `Some(req)` and any candidate encodes an effort suffix (e.g., Antigravity):
   - Pick the **highest supported level at or below `req`** on the ordered scale `minimal < low < medium < high < xhigh < max` (so exact match wins when present; `xhigh` or `max` picks `-high`).
   - If no supported level is at or below `req` (for example, requesting `minimal` when only `-low/-medium/-high` exist), pick the **lowest supported level** (`-low`) and log the fallback.
2. Otherwise prefer an exact non-dated, non-effort full ID (`claude-opus-5-5`) over a short alias (`opus`).
3. If the provider only exposes effort-suffixed IDs and `requested_effort` is `None`, pick deterministically: `medium` → `high` → `low` → `xhigh` → `minimal` → first listed.
4. If only dated snapshots exist, pick the newest date.

---

## 3. Model Discovery Audit & Target Design (P0)

### 3.1 Verified Availability vs Suggested / Custom Models

Today `hub.rs:10752–10813` mixes live discovered models, `known_models` failure fallbacks, `custom_models`, and `default_model` into one `ProviderInstance.models` vec, while `chains.rs:665` states that a built-in catalog is a suggestion rather than entitlement.

We separate them on `ProviderInstance`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogSource {
    /// Models returned by a live authenticated discovery call for the current credential generation.
    Live,
    /// Shipped list for a driver that provides no quiet discovery command (currently Claude Code).
    Builtin,
    /// Last live-verified catalog for the same credential generation, retained after a transient refresh failure.
    CachedStale,
    /// Discovery failed (or account is not authenticated) and no live catalog exists for this credential generation.
    Failed,
    /// Driver explicitly does not support model discovery and has no guaranteed built-in list (Cursor, Gemini CLI).
    Unsupported,
}
```

Fields on `ProviderInstance`:
- `verified_models: Vec<String>` — populated **only** from a live authenticated discovery call for the current `credential_generation`. Cleared immediately on sign-out or credential replacement.
- `catalog_source: CatalogSource` — authoritative status (`catalog_builtin: bool` stays synchronized for backward compatibility).
- `custom_models: Vec<String>` and `default_model: Option<String>` — kept separate from `verified_models`.
- `discovered_at_ms: Option<i64>` (last successful discovery), `last_discovery_attempt_ms: Option<i64>`, `discovery_error: Option<String>`, `discovery_failure_kind: Option<String>`, `consecutive_discovery_failures: u32`.
- Legacy `models: Vec<String>` stays populated as a read-only projection for existing UI/IPC readers; routing and pre-fill inspect `catalog_source` and `verified_models` directly.

### 3.2 Per-Driver Audit & Testable Outcomes

| Driver | Source Location | Discovery Mechanism | Expected Testable Outcomes |
|---|---|---|---|
| **Claude (`claudeAgent`)** | `drivers/claude.rs:1651` | Shipped `MODEL_ALIASES` (CLI has no quiet list command). | Returns `CatalogSource::Builtin` with full IDs (`claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5`, `claude-fable-5-2`) and aliases. Requires `known_signed_in` before pre-fill/routing uses it. |
| **Codex (`codex`)** | `drivers/codex.rs:2297` | Paged `model/list` RPC on `codex app-server` (up to 8 pages). | Multi-page valid JSON → `Live`; empty → `Err(Empty)`; malformed JSON → `Err(ParseFailed)`; unauthenticated → `Err(AuthExpired)`; missing binary → `Err(Unavailable)`. |
| **Antigravity (`antigravity`)** | `drivers/acp.rs:1796` | Default account: `agy models` (tab-separated) → fallback ACP `initialize`/`session/new`. Separate account (`needs_file_sign_in`): ACP `initialize`/`session/new` (`configOptions`/`availableModels` + grace window). | Valid `agy models` (Opus + Neon variants) or ACP session → `Live`; both fail or zero IDs → `Err` preserving specific failure kind. |
| **OpenCode (`opencode`)** | `drivers/extra_harnesses.rs:1619` | `opencode models` stdout (`provider/model` lines). | Valid lines → `Live`; empty/header-only stdout → `Err(Empty/ParseFailed)`; auth error → `Err(AuthExpired)`; non-zero exit / missing binary → `Err(Unavailable)`. |
| **ACP Registry (`kimi-code`, `glm-acp-agent`, …)** | `drivers/acp.rs:1796`, `probers.rs:450` | ACP `initialize` `_meta.models` → `session/new` (`configOptions` category `model` or `models.availableModels`) + `settled_models` grace wait. | Valid session models → `Live`; empty session → `Err(Unsupported/Empty)`; auth error → `Err(AuthExpired)`; malformed frame → `Err(ParseFailed)`. |
| **OpenRouter, Anthropic API, OpenAI API, Ollama, LM Studio** | `drivers/http_api.rs:2207` | `GET /v1/models` (`data[].id`) or Ollama `GET /api/tags` (`models[].name`). | Valid array → `Live`; HTTP 200 missing array key → `Err(ParseFailed)`; empty array → `Err(Empty)`; HTTP 401/403 → `Err(AuthExpired)`; HTTP 429 → `Err(RateLimited)`. |
| **Pi (`pi`)** | `drivers/extra_harnesses.rs:1619` | `pi --list-models` parsed via `detect::pi_models`. | Valid → `Live`; empty → `Err(AuthExpired)`; unparseable → `Err(ParseFailed)`. |
| **Cursor (`cursor`) & Gemini CLI (`gemini`)** | `drivers/extra_harnesses.rs:1623` | No quiet CLI list command. | Returns `Err(Unsupported)` loudly → `CatalogSource::Unsupported`, `discovery_error = "the tool does not provide a model list"`. Never stored as a silent empty `Live` catalog. |

### 3.3 Large Catalog Cap (`MAX_CATALOG_MODELS = 500`)

Before truncating `sanitize_catalog` at `MAX_CATALOG_MODELS = 500` (`hub.rs:10178`), prioritize entries in this order:
1. Models referenced by currently saved routing chains (`ChainConfig.chains` in PR A; plus `ModelRoutingConfig.role_models` once added in PR B), `default_model`, or `custom_models`.
2. Models matched by `pricing/prices.json` or `roles/suggestions.json`.
3. Remaining discovered models in provider order.

This ensures PR A has zero forward dependency on PR B while guaranteeing OpenRouter's 500+ catalog never drops frontier models.

### 3.4 Engineering Defaults: Schedule, TTL, and Backoff

- **Unified due check** shared by startup (`refresh_stale_catalogs`, updating `hub.rs:10674` from 24h) and background scheduler (`refresh_due_catalogs`):
  - **Healthy live catalog** (`discovery_error.is_none()`): due when `now - discovered_at_ms >= 6h` (`CATALOG_TTL_MS = 21_600_000`).
  - **Failed catalog** (`discovery_error.is_some()`): due when `now - last_discovery_attempt_ms >= backoff(consecutive_discovery_failures)` where backoff is **5m** (1st failure) → **15m** (2nd) → **60m** (3rd+, capped at 60m); resets to `0` on next success.
  - **Never attempted / empty:** due immediately.
- **Scheduler wake interval:** **5 minutes** in `tammad/src/daemon.rs` (cancellable on daemon shutdown), matching the shortest 5-minute retry backoff.
- **Transient failure retention:** Keep same-credential-generation `verified_models` as `CachedStale` alongside `discovery_error`.
- **Test update note:** `crates/tamma-providers/tests/account_models.rs:35–58` currently tests a **failed** (`AuthExpired`) discovery staying unrefreshed for 24h; D13-3 updates that test to verify both rules separately — (a) healthy live catalog stays fresh for 6h, and (b) failed discovery retries after 5m → 15m → 60m backoff.

---

## 4. Data Shape and Storage

Stored inside `HubState` in `TAMMA_HOME/providers/state.json` (atomic writes under `ProviderHub`'s mutex; `#[serde(default)]` for loading existing state files).

```rust
/// Identifies a native company ("anthropic", "openai", "google", "moonshot", "zhipu", "local")
/// or a third-party provider ("opencode", "antigravity", "openrouter", "orca-router", "pi", "cursor", ...).
pub type ProviderGroupKey = String;

/// Ordered canonical reasoning effort scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleModelEntry {
    /// Canonical model slug (e.g. "claude-opus-5-5", "gemini-4-neon").
    pub canonical_model: String,
    /// Optional reasoning effort preference for this model in this role (None = role/provider default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    /// Optional model-wide compatible tier (matched by canonical model slug in chains.rs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    /// Optional model-wide allow_roles (roles and/or task_types; chains.rs:683).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_roles: Vec<String>,
    /// Optional model-wide deny_roles (roles and/or task_types; chains.rs:683).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_roles: Vec<String>,
}

/// Preserved per-(role, account, wire_model) metadata from legacy flat chains when two
/// accounts or two effort variants on the same account (e.g. Antigravity Opus Low vs High)
/// had different tiers or role/task_type filters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyEntryOverride {
    /// Set to `true` when intersecting two non-empty `allow_roles` lists produced the empty set
    /// (since an empty `ChainEntry.allow_roles` means "allow all" in chains.rs:176, the resolver
    /// omits an excluded entry instead of emitting an unrestricted empty list).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub excluded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_roles: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelRoutingConfig {
    /// Schema version (1 for 3-list model routing).
    #[serde(default)]
    pub version: u32,
    /// True once legacy chain migration has run OR on a fresh install (initialized to `true`
    /// when no prior saved chains exist, so fresh installs never migrate their own pre-filled chains).
    #[serde(default)]
    pub migrated: bool,
    /// List 1: per work role (`chat`, `developer`, `tester`, `architect`, `reviewer`, `writer`, `ux_designer`, `lead`)
    /// ordered list of unique canonical models (no accounts). Presence of a key means the role is configured
    /// (distinguishing an unserved configured role from an unconfigured role).
    #[serde(default)]
    pub role_models: BTreeMap<String, Vec<RoleModelEntry>>,
    /// Durable per-ROUTING-role SwitchPolicy (keyed by canonical routing role such as `"reviewer"`,
    /// `"security"`, `"implementer"`, `"repairer"`, `"architect"`, `"planner"` — matching roles.rs:295–305),
    /// stored independently of materialized ChainConfig.chains so secondary routing roles keep distinct
    /// allow/deny rules and unserved roles/scoped chains never lose global policies.
    /// Updated atomically alongside ChainConfig on `provider.routing.switching.set`.
    #[serde(default)]
    pub role_policies: BTreeMap<String, SwitchPolicy>,
    /// Migrated account/variant-specific entry overrides, keyed by `"{work_role}|{folded_instance_id}|{wire_model}"`
    /// (with conservative conflict merge when two variants collapse to one derived entry; see §7.1 & §10 #9).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub legacy_entry_overrides: BTreeMap<String, LegacyEntryOverride>,
    /// Roles explicitly edited/accepted by the user (never auto-modified on later refreshes).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub customized_roles: BTreeSet<String>,
    /// List 2: account order inside each native company AND inside each multi-account third-party provider.
    #[serde(default)]
    pub provider_accounts: BTreeMap<ProviderGroupKey, Vec<ProviderInstanceId>>,
    /// List 3: ordered list of third-party PROVIDERS (not individual accounts), e.g. ["antigravity", "opencode", "openrouter"].
    #[serde(default)]
    pub third_party_providers: Vec<ProviderGroupKey>,
    /// One-time migration notice (cleared when dismissed or after saving).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_notice: Option<RoutingMigrationNotice>,
}
```

### 4.1 Provider Groups & Multi-Account Third-Party Providers

- **Native company key:** `account.driver.vendor()` (`anthropic`, `openai`, `google`, `moonshot`, `zhipu`, `local`).
- **Third-party provider key:** `account.driver.display_provider()` (`opencode`, `openrouter`, `pi`, `cursor`, `antigravity`, future `orca-router`).
- Multiple accounts of one third-party provider (e.g. `opencode-work`, `opencode-personal`) occupy **one** slot (`"opencode"`) in `third_party_providers`, with their relative order stored in `provider_accounts["opencode"]`.
- Hybrid native providers (e.g., Antigravity) appear in their native company group (`google`) for native models and in `third_party_providers` (`antigravity`) for other companies' models they verify.

---

## 5. Pure Resolver & Runtime Failover Design

### 5.1 Pure Resolver (`crates/tamma-providers/src/model_routing.rs`) & Metadata on `ChainEntry`

**Metadata stays ON `ChainEntry`, never in parallel position-indexed vectors:**
`hub.rs:3130` reorders `chain.entries` (`fallback_order` / `reviewer_order`) and `hub.rs:3255` inserts a pinned `ChainEntry` at index `0`. Storing `canonical_model` or `effort` in parallel position-indexed vectors would misalign metadata whenever entries move. Instead, extend `ChainEntry` directly with optional fields:
- `#[serde(default, skip_serializing_if = "Option::is_none")] pub canonical_model: Option<String>`
- `#[serde(default, skip_serializing_if = "Option::is_none")] pub effort: Option<ReasoningEffort>`

Any entry created without `canonical_model` (pins inserted at `hub.rs:3255`, legacy scoped chains) computes its canonical slug on the fly via `canonical_model::parse_model(&entry.model, inst, pricing)`.

```rust
pub struct ResolvedRoleChain {
    /// None when zero entries are served (never writes an invalid 0-entry ProviderChain).
    /// Each ChainEntry carries its own `canonical_model` and `effort`.
    pub chain: Option<ProviderChain>,
    /// Read-only per-model account breakdown for Settings → Roles.
    pub model_accounts: Vec<ModelAccountBreakdown>,
    /// Visible warnings (unserved models, chain truncated at 64, role has zero serving accounts).
    pub warnings: Vec<RoutingWarning>,
}
```

Resolution steps for one `WorkRole`:
1. Build `CatalogIndex` over all live (`state != Removed`), enabled, active accounts:
   - Include `verified_models` (`Live` or `CachedStale`), `Builtin` (signed-in Claude Code), and explicit `custom_models`/`default_model`. Never include `Failed`/`Unsupported` fallback guesses or unauthenticated accounts (`InstanceState::AuthRequired`).
2. For each unique `RoleModelEntry` in `routing.role_models[role]` (deduplicated by `canonical_model` so duplicate `(instance_id, model)` pairs can never violate `chains.rs:353–358`):
   - **Step A (Native company accounts):** Walk `provider_accounts[native_vendor]` (plus any enabled native accounts not yet listed, sorted by `created_at_ms`, `instance_id`). For each account serving `canonical_model`, pick its wire ID via `select_provider_variant(candidates, entry.effort)`. Look up `legacy_entry_overrides["{role}|{folded_id}|{wire_model}"]`: if `excluded == true`, skip emitting this entry; otherwise emit `ChainEntry` carrying `canonical_model = Some(entry.canonical_model)`, `effort = entry.effort`, and merged `tier`, `allow_roles`, and `deny_roles`. Record `instance_id` in `seen_for_model`.
   - **Step B (Third-party providers, by provider then account):** Walk `third_party_providers` (plus any unlisted third-party-eligible provider key). For each provider key `P`, walk `provider_accounts[P]` (plus any unlisted enabled accounts of `P`). Skip accounts already in `seen_for_model` or marked `excluded == true` in `legacy_entry_overrides`. Emit `ChainEntry` with the same variant selection, `canonical_model`, `effort`, and override merge.
   - **Step C (Unserved model):** If neither step emitted an entry, omit from `entries` and push `RoutingWarning::ModelUnserved { role, canonical_model, reason }` (`NoProviderOffers` | `AllServingAccountsDisabled` | `AuthRequired` | `DiscoveryFailed`).
3. **Compatible tier matching across equivalent wire IDs (`chains.rs:290–297`, `chains.rs:372–380`):**
   Update `ChainConfig::tier_of` and `ChainConfig::upsert` tier validation so `ModelTier.models` matches entries by **canonical model slug** as well as exact wire ID. That way a tier listing `"claude-opus-5-5"` accepts and classifies `claude-opus-5-5`, `claude-opus-5-5-high`, and `opencode/claude-opus-5-5` identically.
4. **Respect `chains.rs:335` bounds (1–64 entries), durable unserved state & scoped global restrictions (`chains.rs:618`, `hub.rs:9437`):**
   - If `entries.is_empty()`: return `chain: None` + `RoutingWarning::RoleUnserved { role }`. Remove any stale materialized chain from `ChainConfig.chains`, **while keeping `routing.role_models[role]` and every `routing.role_policies[routing_role]` intact**.
   - **Global role restrictions for scoped chains:** Update BOTH `chains::evaluate` (`chains.rs:618`, reading `studio_policy`) AND `ProviderHub::turn_candidates` (`hub.rs:9437`) to read global `role_models` allow/deny rules from durable `routing.role_policies[canonical_role(role)]` (falling back to `chains.get("desktop-{role}")` only before migration). Each routing role (`security` vs `reviewer`, `planner` vs `architect`) keeps its own distinct global restrictions even when the global role is unserved.
   - If `entries.len() > 64`: truncate to the first 64 entries and emit `RoutingWarning::ChainTruncated { role, total_entries, kept: 64 }`.
5. For each `routing_role` in `work_role.routing_roles` (`roles.rs:295–305`), attach its own `routing.role_policies[routing_role]` (defaulting to `ChainConfig.default_policy`) to the derived `desktop-<routing_role>` `ProviderChain`.

### 5.2 Shared Readiness Predicate Across All Admission Paths (`hub.rs:7054, 7410–7484`, `tammad/src/ipc/providers.rs:69–110`)

Today `ranking_error` (`hub.rs:7054`), `missing_rankings` / `require_rankings` (`hub.rs:7410–7448`, called by Chat `orc.chat` at `tammad/src/ipc/providers.rs:69–88`), and `require_ready_for` (`hub.rs:7454–7485`, called by workflows and `brain.run.start` at `tammad/src/ipc/providers.rs:94–102`) each inspect `chains.is_ranked` independently.

Introduce **one** shared predicate on `HubState`:

```rust
pub enum RoleReadiness {
    /// Served by a scoped chain (project/task_type/phase) OR a non-empty global chain.
    Ready,
    /// Configured in ModelRoutingConfig.role_models with no scoped override and 0 served entries.
    Unserved { work_role: &'static str, models: Vec<String> },
    /// Neither a scoped override nor ModelRoutingConfig.role_models configures this role.
    Unconfigured { work_role: &'static str },
}
```

Evaluation order in `HubState::role_readiness(&self, req: &RoutingRequest)`:
1. If any **scoped override** (`project`, `task_type`, or `phase`) in `ChainConfig.chains` matches `req` → `Ready`.
2. Else if a materialized global chain in `ChainConfig.chains` matches `req` → `Ready`.
3. Else if `routing.role_models.contains_key(work_role)` → `Unserved { work_role, models }`.
4. Else → `Unconfigured { work_role }`.

All admission paths (`ranking_error`, `missing_rankings`, `require_rankings`, `require_ready_for`, `require_turn_ranked`) call `role_readiness`:
- `Unconfigured` → `ROLES.NEEDS_RANKING` (unchanged).
- `Unserved` → `ROLES.UNSERVED` naming the configured models and why none can run (never `NEEDS_RANKING`), while preserving `role_policies[work_role]`.

### 5.3 Runtime Model-First Failover (`hub.rs:3019–3064, 3444–3458, 3510–3524`, `hub/model_size.rs:187–198`)

Four runtime paths must respect canonical-model slices on derived chains:

1. **`HubState::preferred()` (`hub.rs:3019–3064`):**
   - Today `preferred()` groups all runnable subscription candidates by `inst.driver.vendor()` across the **entire** chain, so Antigravity's Neon (Google, position 5) can jump ahead of OpenCode's Opus (position 4) when Antigravity's Opus (position 3) hits quota or threshold.
   - **Fix:** Partition candidates by each entry's `ChainEntry.canonical_model` (never a separate position-indexed vector) in role order. Run same-company subscription grouping **inside each canonical-model slice only**, exhausting all runnable/eligible accounts for model #1 (`Opus 5.5`) before evaluating any candidate for model #2 (`Gemini 4 Neon`).
2. **`ContextTooSmall` sibling suppression (`hub.rs:3444–3458` & `tests/weak_model_fallback.rs:819`):**
   - Today `too_small` (`hub.rs:3448–3458`) becomes `false` whenever ANY other eligible model on `cur.instance_id` fits the prompt, causing `chains.rs:698–705` to exclude a larger-context sibling subscription for model #1 (`ActiveSubscriptionHasQuota`) in favor of model #2 on the current account (enforced today by `tests/weak_model_fallback.rs:819`).
   - **Fix:** On derived model-routing chains, scope the `!plain.iter().any(...)` check in `hub.rs:3452–3458` to entries sharing the **same canonical model** as `cur.position`. A larger-context sibling for model #1 (`claude-2` Opus) then takes the turn instead of downgrading to model #2 (`claude-1` Sonnet). Update `tests/weak_model_fallback.rs:819` (keeping legacy flat-chain coverage or updating to scoped override) and add a derived-chain regression test.
3. **Recovered-sibling `advance` check (`hub.rs:3510–3524`):**
   - Today `advance` checks `sw[cur.position + 1..].iter().any(|d| d.eligible && sibling(d))` across the whole chain, so a later sibling offering model #2 can exclude a recovered sibling offering model #1.
   - **Fix:** Restrict both `sibling(d)` and the `advance` exclusion filter to entries sharing the **same canonical model** as `cur.position`.
4. **Model sizing (`crates/tamma-providers/src/hub/model_size.rs:187–198`):**
   - Today `Hint::apply` in `DecisionMode::Act` can replace `*selected` with `pair.small` or `pair.large` on `selected.instance_id`.
   - **Fix:** Enforce the owner-decided precedence rule (§10): recommended default allows model sizing to switch only to a model that is also ranked in `role_models[role]` (matched by canonical slug) on the same account, never to an unranked model.

### 5.4 Context Window Checks & Standing (`hub.rs:1439, 3310`, `roles.rs:656`)

- For derived model-routing chains, `StateOracle.chosen` (`hub.rs:3310`) holds **only** explicit per-turn user picks/pins (`manual` at `hub.rs:3317`) — never auto-derived `(account, model)` pairs — so `StateOracle::context_needed` (`hub.rs:1439`) always enforces context-window checks on derived entries.
- `roles::standing` (`roles.rs:656`) marks a derived entry as `named` only when the role is in `customized_roles` and the user explicitly added that canonical model — never for auto-prefilled entries.

### 5.5 Reviewer Independence (`roles.rs:606–619, 801–841`)

- Upgrade `roles::class_of` / `classify` (`roles.rs:606–619`) to compare `CanonicalModelId::vendor` and `CanonicalModelId::slug`:
  - Same `canonical.slug` (e.g., `claude-opus-5-5` via Claude vs `claude-opus-5-5-high` via Antigravity or `opencode/claude-opus-5-5` via OpenCode) → **`FreshSession`**.
  - Same `canonical.vendor`, different `canonical.slug` (e.g., `claude-opus-5-5` vs `claude-fable-5-2`) → **`CrossModel`**.
  - Different `canonical.vendor` (e.g., `anthropic` vs `openai` or `google`) → **`CrossProvider`**.
  - Unknown/empty author model → at most **`FreshSession`**.
- In `roles::reviewer_order` (`roles.rs:801–841`), when routing via `ModelRoutingConfig`, order only the entries in the derived Reviewer chain and **never** synthesize unranked models from `account.models`.

### 5.6 Per-Attempt Effort Resolution, Provider Mapping & Fallback

Each `ChainEntry` carries `effort: Option<ReasoningEffort>` (populated from `RoleModelEntry.effort`).

#### Per-Attempt Resolution BEFORE Eligibility, Quota & Option Checks

Effective effort is resolved **per attempt BEFORE `chains::evaluate` AND BEFORE `check_turn_options` (`hub.rs:8776`)**:
1. **Precedence:** Explicit per-turn `TurnSpec.options.reasoning_effort` > `entry.effort` (from `RoleModelEntry`) > `default_role_turn_options` (`hub.rs:970`) > provider default.
2. **Pre-evaluation wire-ID resolution (Antigravity & suffixed-ID providers):** Inside `resolve_turn_chain_standing` (before `chains::evaluate` runs), if a turn supplies a per-turn effort override (for example, `Low` on a `High` role), re-resolve each Antigravity entry's `entry.model` wire ID from that account's verified catalog using `select_provider_variant(candidates, effective_effort)` so `chains::evaluate` checks eligibility, model availability, context window, and per-model quota against `claude-opus-5-5-low` (not `-high`)!
3. **Pre-validation option fallback (`hub.rs:8776`):** For flag-based providers, map the effective effort through the fallback rule below against `driver::model_options(driver, config, selected.model)` **before** `check_turn_options` (`hub.rs:8776`) runs, so an unsupported role or fallback effort is stepped down or omitted cleanly instead of failing with `HubError::invalid`.

#### Per-Provider Effort Mapping (Verified Capabilities Only)

| Provider / Driver | Verified Supported Levels | Native Wire Mechanism |
|---|---|---|
| **Antigravity (`antigravity`)** | Only levels present in that account's verified suffixed wire IDs (e.g., `-low`, `-medium`, `-high`) | Selected directly as `entry.model` via `select_provider_variant` BEFORE `chains::evaluate` (e.g., `claude-opus-5-5-high`, `claude-opus-5-5-low`, `gemini-4-neon-medium`). No separate effort flag sent. |
| **Claude (`claudeAgent`)** | `low`, `medium`, `high`, `xhigh`, `max` (`drivers/claude.rs:1576`, `stream_json` transport only) | `TurnOptions.reasoning_effort` → `--effort=<level>` (`drivers/claude.rs:1331`). (`agent_sdk` advertises none → omit flag.) |
| **Codex (`codex`)** | `minimal`, `low`, `medium`, `high` (`gpt-5`/`gpt-6`/`codex`); `low`, `medium`, `high` (`o1`/`o3`/`o4`) (`drivers/codex.rs:2196`) | `TurnOptions.reasoning_effort` → `model_reasoning_effort` (`codex.rs:1569` on `app-server`, `--config=model_reasoning_effort=<level>` at `codex.rs:1986` on `exec`). |
| **OpenAI API (`openaiApi`)** | `low`, `medium`, `high` ONLY (`drivers/http_api.rs:2097`, reasoning models only) | `TurnOptions.reasoning_effort` → `reasoning.effort` / `reasoning_effort` (`http_api.rs:455`). |
| **OpenCode (`opencode`)** | **Verified per-model variant support only** (none advertised today because `opencode models` reports no per-model variants; `extra_harnesses.rs:1485, 1508` are the insertion points where `--variant` / bridge `"variant"` will be added, as nothing emits it today) | Omit `--variant` whenever per-model variant support is not verified; pass `--variant=<level>` (or bridge `"variant"`) only when verified for that model. |
| **Other drivers (`openrouter`, `anthropicApi`, `acpRegistry:*`, `pi`, `cursor`, `gemini`, `ollama`, `lmstudio`)** | Only if `driver::model_options` advertises verified `reasoning_effort` choices for that model; otherwise none. | Omit effort flag and use provider default without failing the turn. |

#### Deterministic Fallback Rule (Owner Decision)

Never fail a turn or skip an eligible account because it does not offer the exact requested effort:
1. **Highest supported level at or below the request:** On the ordered scale `minimal (0) < low (1) < medium (2) < high (3) < xhigh (4) < max (5)`, pick the highest supported level `s` such that `s <= requested` (exact match wins; e.g., requesting `max` or `xhigh` on Codex or Antigravity selects `high`; requesting `high` when only `[low, max]` exist selects `low`).
2. **Lowest supported level when none is at or below the request (logged):** If every supported level is strictly above `requested` (for example, requesting `minimal` on Claude or OpenAI API whose lowest level is `low`), pick the **lowest supported level** (`low`) and log the step-up (`tracing::info!` + `PROVIDER_RUN.ROLE.RESOLVED`).
3. **No verified effort support on the provider/model:** Omit the effort flag (or keep the default wire ID) and run on the provider's default (logged).
4. **Observability:** Record `requestedEffort` and `resolvedEffort` (or `default` when omitted) in `PROVIDER_RUN.ROLE.RESOLVED`.

---

## 6. Pre-Fill and Automatic Updates

### 6.1 Pre-Fill (Verified, Active, Signed-In Only)

1. Collect eligible accounts: enabled, `InstanceState::Active`, and authenticated (`known_signed_in` for subscriptions; paid API & project-restricted inclusion governed by Lawh choice §10).
2. Collect each eligible account's verified canonical models (`Live` / `CachedStale`, plus `Builtin` for signed-in Claude Code). Exclude weak models (`suggestions::weak_model`) and `Failed`/`Unsupported` accounts.
3. Filter `roles/suggestions.json` (`SuggestionTable::shipped()`) per role to models present in that verified set.
4. For `reviewer`, place a verified model from a different vendor than `developer`'s #1 model first when available.
5. Seed `provider_accounts` and `third_party_providers` from configured accounts in registration order.

### 6.2 Auto-Update Triggers

| Event | Action on `ModelRoutingConfig` |
|---|---|
| **Account registered** | Append to `provider_accounts[group]` and (if multi-vendor) `third_party_providers`. Background discovery starts immediately. |
| **Catalog refreshed** | If a native account newly verifies a non-native model, append its provider key to `third_party_providers` if absent. Re-run pre-fill for **uncustomized** roles only (never touch `customized_roles`). Recompute derived chains. |
| **Account removed** | Remove `instance_id` from `provider_accounts` (prune empty third-party provider key). Keep `role_models` and `role_policies` intact; recompute derived chains and emit unserved warnings. |
| **Account enabled / disabled** | Keep order in `provider_accounts`; recompute derived chains immediately. |
| **User edits a role** | Add role to `customized_roles`. |

---

## 7. Migration, Direct Chain Writes & Flat-Ranking Writers

### 7.1 Fresh Install Initialization & One-Time Startup Migration (`ProviderHub::open`)

- **Fresh installs (`!state.routing.migrated && state.chains.chains.is_empty()`):** Initialize `state.routing.migrated = true` and `state.routing.version = 1` immediately (before any pre-fill runs) and persist. A fresh install therefore NEVER mistakes its own pre-filled chains for legacy chains on the next restart and leaves `customized_roles` empty until the user explicitly edits a role.
- **Upgrades (`!state.routing.migrated && !state.chains.chains.is_empty()`):**

1. **Inspect primary AND secondary chains:** Walk all global saved chains across every `WorkRole` and all of its `routing_roles` (`implementer`/`debugger`/`repairer`/`devops`, `architect`/`planner`, `reviewer`/`security`, `researcher`/`analyst`/`triager`).
2. **Derive `provider_accounts` and `third_party_providers`:** Record first-seen native accounts per company and first-seen third-party providers (plus per-provider accounts) across chains in priority order (`chat → developer → architect → reviewer → tester → lead → writer → ux_designer`), appending remaining live accounts.
3. **Derive `role_models`, migrate unambiguous effort & preserve variant/account restrictions:**
   - For each `WorkRole`, deduplicate entries by `canonical_model` (preserving first-seen order) into `role_models[work_role]` so no duplicate canonical model ever generates duplicate `(instance_id, model)` pairs (`chains.rs:353–358`). Resolve empty `model: ""` via `account.default_model` or first verified/built-in model (empty legacy entries with no default/verified/built-in catalog — such as Cursor or Gemini CLI — follow the owner's Lawh decision in §10 #10).
   - **Migrate unambiguous effort suffixes:** If all migrated entries for `(work_role, canonical_model)` that carry an effort suffix agree on one level (for example, Antigravity `claude-opus-5-5-high`), set `RoleModelEntry.effort = Some(High)`. If multiple conflicting effort variants existed on the same account (e.g., Antigravity `claude-opus-5-5-low` and `claude-opus-5-5-high`), pick the first-seen effort for `RoleModelEntry.effort` and record the conflict in `migration_notice`.
   - **Preserve `ChainEntry.allow_roles`, `ChainEntry.deny_roles` (including `task_type` filters, `chains.rs:683`), and explicit `ChainEntry.tier` verbatim:**
     - If every migrated entry for `(work_role, canonical_model)` shares the same `tier` / `allow_roles` / `deny_roles`, store them on `RoleModelEntry`.
     - If different accounts OR different effort variants on the same account (`claude-opus-5-5-low` vs `claude-opus-5-5-high`) had different restrictions or tiers, store each variant's metadata in `routing.legacy_entry_overrides["{work_role}|{folded_instance_id}|{wire_model}"]`.
     - **Safe `allow_roles` intersection rule (never widens to unrestricted):** Because `chains.rs:176` treats an empty `allow_roles: []` as "allow all", treat an empty input `allow_roles` as the **universal set** (`U ∩ A = A`, `U ∩ U = U`). When intersecting two **non-empty** `allow_roles` lists (`A ∩ B`): if the intersection is non-empty, keep it; if `A ∩ B = ∅` (disjoint allow-lists, e.g. `["coding"]` vs `["review"]`), set `LegacyEntryOverride.excluded = true` so the resolver omits that entry instead of emitting an unrestricted empty `allow_roles: []`, and record it in `migration_notice`. Always union `deny_roles`.
   - **Preserve distinct per-routing-role policies (`roles.rs:295–305`):** Copy each routing role's saved `SwitchPolicy` (including its `role_models` allow/deny rules) into `routing.role_policies[routing_role]` independently (so `security` keeps its distinct rules separate from `reviewer`, and `planner` separate from `architect`).
   - When secondary routing roles differ from the primary role in model order or policies, handle according to the Lawh decision (§10 #7) and record adjusted roles in `migration_notice`.
4. **Preserve project/task/phase chains:** Any chain with `scope.project.is_some()`, `scope.task_type.is_some()`, or `scope.phase.is_some()` remains untouched in `ChainConfig.chains` and keeps winning via `ChainScope::specificity()`.
5. **Mark customized & save atomically:** Add migrated roles to `customized_roles`, set `migrated = true`, save atomically, and emit `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED`.

### 7.2 Direct Global Chain Writes, Switching Policy Writer & All Flat-Ranking Writers

- **`provider.routing.switching.set` (`hub.rs:6985–6998`, `chains.rs:435–444`, called by Desktop `daemon.svelte.ts:1934`):**
  Update `ProviderHub::set_switching` to atomically apply `SwitchingSettings` (`mode`, `preemptive_threshold_pct`, `auto_return_on_recovery`) to **both** `chains` (default + materialized + scoped chains) AND every entry in `routing.role_policies` (including unserved roles, preserving each role's `role_models` allow/deny rules). Without this, the next catalog refresh or routing recomputation would silently revert switching settings.
- **`tammad/src/ipc/providers.rs:551–561` (`provider.routing.chain.set`, `provider.routing.chain.remove`, `provider.roles.set`):**
  - Scoped chains (`project`, `task_type`, or `phase` set) continue to be written/removed via `provider.routing.chain.set` / `.remove`.
  - Once `routing.migrated` is true, direct writes/removals targeting global role chains (`desktop-<routing_role>` with no project/task/phase scope) through `chain.set`, `chain.remove`, or legacy `provider.roles.set` return an explicit `InvalidRequest` / `Conflict` error directing callers to `provider.routing.set`, preventing silent divergence between `ModelRoutingConfig` and materialized `ChainConfig.chains`.
- **`crates/tamma-providers/src/hub.rs:7208` (`offer_accounts_locked`):** Replace direct flat `roles::offer_accounts` mutations with `ModelRoutingConfig` auto-updates.
- **`apps/desktop/src/lib/settings/rolesPrompt.svelte.ts:166` (`useSuggested`):** Call `provider.routing.set` accepting the pre-filled model order.
- **`crates/tamma-cli/src/unattended.rs:406` (`ranking --accept-suggested`):** Call `provider.routing.set` with `{"accept_suggested": true, "expected_revision": rev}` (using the server-generated unattended path in §8.1).

---

## 8. IPC, Authorization & DCB Events

### 8.1 JSON-RPC Methods, Tauri `DaemonOp` & Governance (`crates/tammad/src/ipc/governance.rs`)

- **New RPC methods (`crates/tammad/src/ipc/providers.rs`) and production Tauri wiring (`apps/desktop/src-tauri/src/daemon_ops.rs` `DaemonOp` enum at line 254 + `plan()` dispatch at line 2341, plus `apps/desktop/src/lib/ipc/daemon-ops.ts` and test coverage in `daemon_op_cases.rs`):**
  - **`provider.routing.get`** (`provider_routing_get`): Returns `revision`, `role_models`, `role_policies`, `customized_roles`, `provider_accounts`, `third_party_providers`, per-role `resolved` (`model_accounts`, `warnings`), `available_models`, and `migration_notice`.
  - **`provider.routing.set`** (`provider_routing_set`, CAS on `expected_revision`): Updates `role_models`, `provider_accounts`, `third_party_providers`, `role_policies`/`rules`, or `accept_suggested: true`; recomputes derived chains atomically.
  - **`provider.routing.migration.dismiss`** (`provider_routing_migration_dismiss`): Clears `migration_notice`.
  - **`provider.accounts.models.refresh_all`** (`provider_accounts_models_refresh_all`): Triggers immediate discovery for all enabled accounts.
- **Desktop-only gate (`governance.rs:324–328`):** Add `"provider.routing.set"` and `"provider.routing.migration.dismiss"` to the Desktop-session-only list alongside `"provider.roles.set" | "provider.routing.chain.set" | "provider.routing.chain.remove"`.
- **Unattended CLI exception (`governance.rs:565–579`):** Permit `"provider.routing.set"` under `unattended_setup` **ONLY** when:
  ```rust
  only_keys(raw, &["accept_suggested", "expected_revision"])
      && field("accept_suggested") == Some(&Value::Bool(true))
      && field("expected_revision").and_then(Value::as_u64).is_some()
  ```
  Additionally, the `RoutingSetSpec` deserialization struct requires `expected_revision: u64` (non-optional) on `provider.routing.set` so missing revisions are rejected at deserialization too (because `only_keys` only checks allowed keys, not required keys). The daemon generates pre-filled model orders server-side; unattended callers can NEVER supply `role_models`, `tier`, `allow_roles`, `deny_roles`, or `role_policies`.

### 8.2 DCB Events (`crates/tamma-providers/src/events.rs`)

No secrets, emails, or machine paths ever appear in payloads.

| Event Type | Trigger | Key Payload Fields |
|---|---|---|
| `PROVIDER.ACCOUNT.MODELS_REFRESHED` (enriched) | Discovery finishes | `provider_instance_id`, `accountId`, `status`, `modelCount`, `verifiedModelCount`, `canonicalModelCount`, `catalogSource`, `discoveryError`, `discoveryFailureKind`, `changed`, `configGeneration` |
| `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED` (new) | Discovery fails or returns empty | `provider_instance_id`, `accountId`, `failureKind`, `reason`, `retainedCachedCount`, `consecutiveFailures`, `attemptAtMs` |
| `PROVIDER_FAILOVER.MODEL_ROUTING.UPDATED` (new) | Any of the 3 lists changes | `revision`, `source` (`user` \| `auto_add` \| `catalog_refresh` \| `account_removed` \| `unattended`), `changedSections`, `warningCount` |
| `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED` (new) | One-time startup migration | `revision`, `migratedRoles`, `companyGroups`, `thirdPartyProviders`, `adjustedRoles` |
| `PROVIDER_FAILOVER.CHAIN.UPDATED` (existing) | Derived chains change | Existing payload shape unchanged |

---

## 9. Desktop UI & Proposals (Not in Scope)

### 9.1 Desktop Settings UI (`apps/desktop`)

Keep the existing two pages under **Settings → AI accounts**:
- **`RolesPanel.svelte` (`Roles`):** Reads `provider.routing.get`. Edits model-only lists per role (drag + keyboard arrows) with an optional **Effort** selector per model row (`Default`, `Minimal`, `Low`, `Medium`, `High`, `Extra high`, `Max`), shows read-only computed account trails per model, inline unserved-model warnings, empty-role warning, discovery-failure summary banner, and dismissible migration notice.
- **`ProvidersSettingsPanel.svelte` (`Accounts`):** Groups native accounts by company with per-company reordering; shows a **Third-party providers** section ordered by provider (with nested account ordering when a provider has >1 account); shows per-account catalog status badge (`Live`, `Built-in`, `Stale`, `Unsupported`, `Discovery failed`) + Refresh / Refresh all.
- **Live updates:** Refreshes automatically on `MODELS_REFRESHED`, `MODELS_DISCOVERY_FAILED`, and `MODEL_ROUTING.UPDATED` unless the user has unsaved edits.

### 9.2 Proposals (Not in Scope — Deferred)

- Passive Claude model learning from completed turns' `actualModel`.
- Clickable account chips in Roles jumping to Accounts.
- Auto-appending newly discovered models into already-customized roles.

---

## 10. Open Design Choices for Owner Decision (Lawh)

1. **Paid API accounts & project-restricted accounts in auto-routing / pre-fill:** Subscriptions only in pre-fill (paid API & project-restricted opt-in) [Recommended] vs. include paid API keys after subscriptions vs. include all active accounts unconditionally.
2. **Removing a role's last model:** Allow saving with a warning and suspend runs for that role with `ROLES.UNSERVED` (preserving policy/rules) [Recommended] vs. block saving an empty role list vs. auto-restore pre-filled defaults.
3. **Role model order vs reviewer independence precedence:** Stay strictly within Reviewer's ranked models, ordering `CrossProvider → CrossModel → FreshSession` by canonical model/vendor without injecting unranked models [Recommended] vs. follow Reviewer's model order strictly with a warning when #1 matches the author vs. allow injecting an unranked model from the same account.
4. **Built-in & stale/failed catalogs in computed model lists:** Allow `Live`, `CachedStale`, and signed-in Claude `Builtin` (with visible badges) while excluding `Failed` and `Unsupported` accounts unless user sets explicit custom/default models [Recommended] vs. fail closed on `CachedStale` too vs. fall back to `known_models` silently.
5. **Legacy chain migration UX:** Automatic one-time migration on startup with a dismissible notice for any adjustments [Recommended] vs. silent migration unless unmappable vs. manual opt-in "Upgrade" button.
6. **Model-sizing (TypeSafe Jev P3) precedence vs role model order:** Allow Jev P3 `small`/`large` sizing only when the target canonical model is also in the role's model list [Recommended] vs. disable Jev P3 overrides whenever the user has customized the role's model order vs. let Jev P3 freely pick its configured `small`/`large` pair ahead of role order.
7. **Unreconcilable secondary routing-role chains or differing policies during migration (e.g., `security` differing from `reviewer`, or `planner` from `architect`):** Unify the model order into the primary work role while keeping distinct per-routing-role `SwitchPolicy` / `role_models` rules in `routing.role_policies[routing_role]` (listing adjusted secondary roles in the dismissible migration notice) [Recommended] vs. keep differing secondary chains (order and policy) as read-only legacy overrides until the user explicitly saves that work role vs. unify both model order and policy into the primary work role (dropping secondary-only policy differences with a warning).
8. **Whether automatic pre-fill lets runs execute without explicit user acceptance (and readiness condition for unaccepted pre-fill):** Keep first-run confirmation — `role_readiness` returns `Unconfigured` (`ROLES.NEEDS_RANKING`) for unaccepted pre-filled roles until the user accepts or saves in Settings [Recommended] vs. let `role_readiness` return `Ready` immediately on verified pre-filled lists from signed-in accounts with a one-time info banner.
9. **Account-specific and same-account variant restrictions inside one canonical model that cannot be expressed cleanly in the model-only UI (e.g., `claude-1` vs `claude-2` Opus, or Antigravity `claude-opus-5-5-low` vs `claude-opus-5-5-high` with conflicting restrictions):** Preserve variant-keyed `legacy_entry_overrides` (`{role}|{account}|{wire_model}`) and apply conservative conflict merge (union `deny_roles`; intersect non-empty `allow_roles` treating empty as universal, marking `excluded: true` if disjoint so an entry never becomes unrestricted) whenever two variants collapse to one entry, flagged in the migration notice [Recommended] vs. tighten all accounts/variants of that canonical model to the strictest restriction across the role vs. drop conflicting per-account/per-variant restrictions on migration with an explicit warning.
10. **Legacy entries with an empty `model: ""` and no `default_model`, verified catalog, or built-in catalog (e.g., Cursor or Gemini CLI saved with `model: ""`):** Drop the unmappable entry from `role_models` and flag it in the dismissible migration notice (prompting the user to set a default/custom model) [Recommended] vs. keep a synthetic `<driver>:default` placeholder entry so the account keeps running until edited vs. pause migration for that role and leave its legacy flat chain active until the user resolves it.
