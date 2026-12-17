# Model Routing — Architecture & Design

**Status:** Proposed design (pending owner review)  
**Owner:** Epic D13  
**Related:** [Product spec](../spec/MODEL-ROUTING.md) · [Multi-account providers & failover](./MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md) · [Epic D13 plan](../stories/epic-D13/README.md)

## 1. Overview

TammaDesktop's turn admission and failover use a flat `ProviderChain` (`Vec<ChainEntry>` of `(instance_id, model)` pairs) in [`crates/tamma-providers/src/chains.rs`](../../crates/tamma-providers/src/chains.rs).

We replace hand-edited flat role chains with `ModelRoutingConfig`, which stores three small lists:

1. **Role model order:** `role -> [canonical_model_slug]`
2. **Native company & provider account orders:** `provider_group -> [ProviderInstanceId]` (one ordered list per native company, plus an ordered account list inside each multi-account third-party provider)
3. **Third-party provider order:** `[ThirdPartyProviderKey]` (ordered by **provider**, not individual account)

A pure resolver derives the flat `ProviderChain` (plus warnings and per-model breakdowns) from these three lists and each account's **verified** model catalog.

**Runtime changes required:** Deriving a flat `ProviderChain` alone is **not** sufficient. Four targeted runtime updates are required in `tamma-providers` and `tammad`:
- **`hub.rs` (`preferred()` at lines 3019–3064):** Group same-company subscriptions **within each canonical model slice**, never across models, so a later model on a hybrid provider (e.g., Antigravity Neon) never jumps ahead of a remaining account for an earlier model (e.g., OpenCode Opus).
- **`hub.rs` (`StateOracle::context_needed` at lines 1439, 3310):** Do not treat auto-derived `(account, model)` pairs as explicitly hand-picked pairs that bypass context-window checks.
- **`roles.rs` (`class_of` at lines 606–619 and `reviewer_order` at lines 801–841):** Judge reviewer independence by canonical model and model vendor (not `driver.vendor()`), and do not inject unranked models when routing via `ModelRoutingConfig`.
- **`tammad/src/ipc/governance.rs` (lines 324–328):** Gate new mutating routing RPCs as Desktop-session-only, matching `provider.roles.set`.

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
          ▼  (pure function: resolve_role_chain; 1..=64 bounded)
  Derived ProviderChain + Vec<RoutingWarning> + Vec<ModelAccountBreakdown>
          │
          ▼  (updated hub.rs model-first preferred(), context checks & canonical reviewer independence)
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
    /// Stable canonical key used in storage, UI, and lookup.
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

Signature: `parse_model(raw_id: &str, account: &ProviderInstance, pricing: &Pricing) -> ParsedModel` (takes `&ProviderInstance` so `suggestions::local_endpoint(account)` — `suggestions.rs:452` — checks both `DriverFamily::LocalInference` and loopback/private `config.base_url` hosts!).

1. **Preserve `provider_id`** = `raw_id.trim()`. Lowercase a working copy.
2. **Local endpoint short-circuit (`suggestions::local_endpoint(account)`):**
   If the account talks to Ollama, LM Studio, or a loopback/private `config.base_url`, or if the raw ID has a `LOCAL_PREFIXES` prefix (`ollama/`, `lmstudio/`, `vllm/`, `mlx/`, …):
   - Strip only the local runtime prefix (`ollama/`).
   - Return `vendor = "local"`, `family = base`, `version = None`, `slug = format!("local:{base}")`.
   - A local `claude-opus-5-5` becomes `local:claude-opus-5-5` and **never** collides with Anthropic's `claude-opus-5-5`.
3. **Strip context bracket tag (`[1m]`):** capture into `variant.context_tag`.
4. **Strip provider routing prefix:** split on last `/` (e.g. `opencode/claude-opus-5-5` → prefix `opencode`, `base = "claude-opus-5-5"`; `openrouter/anthropic/claude-opus-5-5` → vendor hint `anthropic`, `base = "claude-opus-5-5"`).
5. **Exact-ID / alias match FIRST (before stripping ANY suffix):**
   Look up `base` directly in `pricing.table().models` (exact `model` or `aliases`, matching `pricing.rs:281` `lookup_base`).
   - If matched, STOP stripping! This guarantees distinct priced models like `gpt-5.1-codex` vs `gpt-5.1-codex-max` (`prices.json:71–72`), `codex-mini-latest`, and `kimi-k3.1-pro-highspeed` are **never** merged.
6. **Date / `-latest` stripping + re-lookup:**
   If step 5 did not match, strip trailing `-YYYYMMDD`, `-YYYY-MM-DD`, or `-latest` into `variant.release_date` and re-check the table.
7. **Effort suffix stripping + re-lookup:**
   If step 6 did not match, check trailing effort suffixes (`-xhigh`, `-high`, `-medium`, `-low`, `-minimal`; and `-max` **only** when the remaining stem matches a known table model so an unknown `foo-max` model is not mangled). Store into `variant.effort` and re-check the table.
8. **Build `CanonicalModelId`:**
   - **Matched in table:** `vendor = row.provider`, `slug = row.model`, `(family, version)` from structured parser rules (`claude-<tier>-<ver>`, `gpt-<ver>-<line>`, `gemini-<ver>-<line>`, `kimi-k<ver>`, `glm-<ver>`, fallback `family = row.model, version = None`).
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
| `Codex` | `gpt-5.1-codex-max` | `gpt-5.1-codex-max` | `openai` | `gpt-codex-max` | `5.1` | none (exact; **not** merged!) |
| `OpenCode` | `opencode/claude-opus-5-5` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | none |
| `OpenRouter` | `anthropic/claude-opus-5-5` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | none |
| `AcpRegistry(kimi-code)` | `kimi-code/k3.1-pro` | `kimi-k3.1-pro` | `moonshot` | `kimi-k` | `3.1-pro` | none |
| `AcpRegistry(glm-acp-agent)` | `glm-4.7` / `zhipu/glm-4.7` | `glm-4.7` | `zhipu` | `glm` | `4.7` | none |
| `Ollama` | `qwen2.5:7b` | `local:qwen2.5:7b` | `local` | `qwen2.5:7b` | none | none |
| `OpenAiApi` (`base_url: http://127.0.0.1:8000`) | `claude-opus-5-5` | `local:claude-opus-5-5` | `local` | `claude-opus-5-5` | none | none |
| `OpenRouter` (unlisted) | `deepseek/deepseek-r2` | `deepseek:deepseek-r2` | `deepseek` | `deepseek-r2` | none | none |

### 2.4 Selecting a Provider Wire ID When Multiple Variants Match

When one account offers multiple wire IDs for the same canonical model (e.g., Antigravity offers `claude-opus-5-5-medium` and `claude-opus-5-5-high`, or Claude Code lists `opus` and `claude-opus-5-5`):

1. Prefer an exact non-dated, non-effort full ID (`claude-opus-5-5`) over a short alias (`opus`).
2. If the provider only exposes effort-suffixed IDs, pick deterministically: `medium` → `high` → `low` → `xhigh` → `minimal` → first listed.
3. If only dated snapshots exist, pick the newest date.

---

## 3. Model Discovery Audit & Target Design (P0)

### 3.1 Verified Availability vs Suggested / Custom Models

Today `hub.rs:10752–10813` mixes three unrelated sources into `ProviderInstance.models`:
- Live discovered models,
- `known_models(&inst.driver)` fallback suggestions written on discovery failure, and
- User `custom_models` and `default_model`.

Meanwhile `chains.rs:665` states: *"A built-in catalog is a suggestion, not an account entitlement list."*

We separate them cleanly on `ProviderInstance`:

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
- `catalog_source: CatalogSource` — authoritative status (keep `catalog_builtin: bool` synchronized for backward compatibility).
- `custom_models: Vec<String>` and `default_model: Option<String>` — kept separate from `verified_models`; never mixed into live discovery results.
- `discovered_at_ms: Option<i64>` (last successful discovery), `last_discovery_attempt_ms: Option<i64>`, `discovery_error: Option<String>`, `discovery_failure_kind: Option<String>`, `consecutive_discovery_failures: u32`.
- Legacy `models: Vec<String>` stays populated as a read-only projection (`verified_models`, or built-in list when `Builtin`, plus `custom_models`/`default_model`) for existing UI/IPC readers, while routing and pre-fill inspect `catalog_source` and `verified_models` directly.

### 3.2 Per-Driver Audit & Testable Outcomes

| Driver | Source Location | Discovery Mechanism | Expected Testable Outcomes |
|---|---|---|---|
| **Claude (`claudeAgent`)** | `drivers/claude.rs:1651` | Shipped `MODEL_ALIASES` (CLI has no quiet list command). | Returns `catalog_source = Builtin` with full model IDs (`claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5`, `claude-fable-5-2`) and aliases. Never reports a fake live failure; requires `known_signed_in` before pre-fill/routing uses it. |
| **Codex (`codex`)** | `drivers/codex.rs:2297` | Paged `model/list` RPC on `codex app-server` (up to 8 pages). | Valid multi-page JSON → `Live`; empty/no valid IDs → `Err(Empty)`; malformed JSON → `Err(ParseFailed)`; unauthenticated → `Err(AuthExpired)`; missing binary → `Err(Unavailable)`. |
| **Antigravity (`antigravity`)** | `drivers/acp.rs:1796` | Default account: `agy models` (tab-separated) → fallback ACP `initialize`/`session/new`. Separate account (`needs_file_sign_in`): ACP `initialize`/`session/new` (`configOptions`/`availableModels` + grace window). | Valid `agy models` (with Opus + Neon variants) or ACP session → `Live`; both fail or parse zero IDs → `Err` preserving specific failure kind (never silent empty). |
| **OpenCode (`opencode`)** | `drivers/extra_harnesses.rs:1619` | `opencode models` stdout (`provider/model` lines). | Valid lines → `Live`; empty or header-only stdout → `Err(Empty/ParseFailed)`; auth stderr → `Err(AuthExpired)`; non-zero exit / missing binary → `Err(Unavailable)`. |
| **ACP Registry (`kimi-code`, `glm-acp-agent`, …)** | `drivers/acp.rs:1796`, `probers.rs:450` | ACP `initialize` `_meta.models` → `session/new` (`configOptions` category `model` or `models.availableModels`) + `settled_models` grace wait. | Valid session models → `Live`; empty session → `Err(Unsupported/Empty)`; auth error → `Err(AuthExpired)`; malformed frame → `Err(ParseFailed)`. |
| **OpenRouter, Anthropic API, OpenAI API, Ollama, LM Studio** | `drivers/http_api.rs:2207` | `GET /v1/models` (`data[].id`) or Ollama `GET /api/tags` (`models[].name`). | Valid array → `Live`; HTTP 200 missing expected array key → `Err(ParseFailed)`; empty array → `Err(Empty)`; HTTP 401/403 → `Err(AuthExpired)`; HTTP 429 → `Err(RateLimited)`. |
| **Pi (`pi`)** | `drivers/extra_harnesses.rs:1619` | `pi --list-models` parsed via `detect::pi_models`. | Valid → `Live`; empty → `Err(AuthExpired)`; unparseable → `Err(ParseFailed)`. |
| **Cursor (`cursor`) & Gemini CLI (`gemini`)** | `drivers/extra_harnesses.rs:1623` | Currently no quiet CLI list command. | Returns `Err(Unsupported)` loudly → `catalog_source = Unsupported`, `discovery_error = "the tool does not provide a model list"`. Never stored as a silent empty `Live` catalog; user-entered `custom_models` / `default_model` still work explicitly. |

### 3.3 Large Catalog Cap (`MAX_CATALOG_MODELS = 500`)

Before truncating `sanitize_catalog` at `MAX_CATALOG_MODELS = 500` (`hub.rs:10178`), prioritize entries in this order:
1. Models referenced in any role in `ModelRoutingConfig.role_models`, `default_model`, or `custom_models`.
2. Models matched by `pricing/prices.json` or `roles/suggestions.json`.
3. Remaining discovered models in provider order.

This guarantees OpenRouter's 500+ model list never drops Anthropic/OpenAI/Google frontier models.

### 3.4 Schedule, TTL, and Backoff (Consistent Cadence)

- **Unified healthy TTL:** `CATALOG_TTL_MS = 6 * 60 * 60 * 1000` (6 hours), used identically by startup `refresh_stale_catalogs()` (`hub.rs:10674`, updated from 24h; `account_models.rs:56` test updated accordingly) and the background scheduler.
- **Scheduler wake interval:** **5 minutes** in `tammad/src/daemon.rs` (cancellable on daemon shutdown), calling `hub.refresh_due_catalogs()` on a blocking thread.
- **Failure retry backoff:** `consecutive_discovery_failures`: 1 → **5m**, 2 → **15m**, ≥3 → **60m** (matches the 5-minute scheduler tick with zero conflict; resets to `0` on next success).
- **Triggers:**
  1. Account added (`register`) — non-blocking background refresh.
  2. Sign-in completed / auth transition (`login`, `detect`) — immediate refresh.
  3. Daemon startup — `refresh_stale_catalogs()`.
  4. Background 5-minute tick — `refresh_due_catalogs()`.
  5. Manual user refresh — single (`provider.account.models.refresh`) or bulk (`provider.accounts.models.refresh_all`).

---

## 4. Data Shape and Storage

Stored inside `HubState` in `TAMMA_HOME/providers/state.json` (atomic writes under `ProviderHub`'s mutex; `#[serde(default)]` for seamless loading of existing state files).

```rust
/// Identifies a native company ("anthropic", "openai", "google", "moonshot", "zhipu", "local")
/// or a third-party provider ("opencode", "antigravity", "openrouter", "orca-router", "pi", "cursor", ...).
pub type ProviderGroupKey = String;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelRoutingConfig {
    /// Schema version (1 for 3-list model routing).
    #[serde(default)]
    pub version: u32,
    /// True once one-time migration from legacy flat chains has run.
    #[serde(default)]
    pub migrated: bool,
    /// List 1: per work role (`chat`, `developer`, `tester`, `architect`, `reviewer`, `writer`, `ux_designer`, `lead`)
    /// ordered list of canonical model slugs (no accounts).
    #[serde(default)]
    pub role_models: BTreeMap<String, Vec<String>>,
    /// Roles the user has explicitly edited (never auto-modified on later refreshes).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub customized_roles: BTreeSet<String>,
    /// List 2: account order inside each native company AND inside each multi-account third-party provider
    /// (keyed by company vendor for native groups, or provider key for third-party providers).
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

### 4.1 Provider Group Keys & Multi-Account Third-Party Providers

- **Native company key** for an account with a native driver: `account.driver.vendor()` (`anthropic`, `openai`, `google`, `moonshot`, `zhipu`, `local`).
- **Third-party provider key** for a multi-vendor driver (`opencode`, `openrouter`, `pi`, `cursor`, future `orca-router`) or a hybrid native driver advertising non-native models (`antigravity`): `account.driver.display_provider()`.
- Multiple accounts of one third-party provider (for example `opencode-work` and `opencode-personal`) share **one** entry (`"opencode"`) in `third_party_providers`, and their relative order lives in `provider_accounts["opencode"]` = `[opencode-work, opencode-personal]`.

---

## 5. Pure Resolver & Runtime Failover Design

### 5.1 Pure Resolver (`crates/tamma-providers/src/model_routing.rs`)

```rust
pub struct ResolvedRoleChain {
    /// None when zero entries are served (never writes an invalid 0-entry ProviderChain).
    pub chain: Option<ProviderChain>,
    /// Parallel canonical slug per entry in `chain`, used by runtime model-first failover.
    pub entry_canonical_models: Vec<String>,
    /// Read-only per-model account breakdown for Settings → Roles.
    pub model_accounts: Vec<ModelAccountBreakdown>,
    /// Visible warnings (unserved models, chain truncated at 64, role has zero accounts).
    pub warnings: Vec<RoutingWarning>,
}
```

Resolution steps for one `WorkRole`:

1. Build `CatalogIndex` over all live (`state != Removed`), enabled, active accounts:
   - Only include models from `verified_models` (when `CatalogSource::Live` or `CachedStale`), or `Builtin` catalog (for Claude Code when signed in), or explicit `custom_models`/`default_model` if explicitly added by the user. Never include `Failed`/`Unsupported` fallback guesses or unauthenticated accounts (`InstanceState::AuthRequired`).
2. For each `canonical_slug` in `routing.role_models[role]`:
   - Determine `native_vendor` of `canonical_slug`.
   - **Step A (Native company accounts):** Walk `provider_accounts[native_vendor]` (plus any enabled native accounts of `native_vendor` not yet listed, sorted by `created_at_ms`, `instance_id`). For each account serving `canonical_slug` (variant selected by §2.4), emit `ChainEntry { instance_id, model: provider_id, .. }`. Record `instance_id` in `seen_for_model`.
   - **Step B (Third-party providers, by provider then account):** Walk `third_party_providers` (plus any other third-party-eligible provider key not yet listed, sorted deterministically). For each provider key `P`, walk `provider_accounts[P]` (plus any unlisted enabled accounts of `P`). Skip accounts already in `seen_for_model`. For each account serving `canonical_slug`, emit `ChainEntry`.
   - **Step C (Unserved model):** If neither Step A nor Step B emitted an entry, omit from `entries` and push `RoutingWarning::ModelUnserved { role, canonical_model, reason }` (`NoProviderOffers` | `AllServingAccountsDisabled` | `AuthRequired` | `DiscoveryFailed`).
3. **Respect `chains.rs:335` bounds (1–64 entries):**
   - If `entries.is_empty()`: return `chain: None` + `RoutingWarning::RoleUnserved { role }`. Never call `ChainConfig::upsert` with 0 entries; remove/mark the role's derived chain unserved so turn admission suspends with an actionable message naming the unserved models.
   - If `entries.len() > 64`: truncate to the first 64 entries (preserving model and account priority) and emit `RoutingWarning::ChainTruncated { role, total_entries, kept: 64 }`.
4. Attach the role's preserved `SwitchPolicy` (`mode`, `preemptive_threshold_pct`, `auto_return_on_recovery`, `role_models` allow/deny rules).

### 5.2 Runtime Failover Update (`crates/tamma-providers/src/hub.rs:3019–3064`)

**Why `hub.rs` must change:** Today `HubState::preferred()` (`hub.rs:3032–3055`) groups all runnable subscription candidates by `inst.driver.vendor()` across the **entire** chain and lifts the entire company group to that company's earliest position.

In a derived model-routing chain:
1. `(claude, claude-opus-5-5)` — Anthropic
2. `(claude-msd, claude-opus-5-5)` — Anthropic
3. `(antigravity, claude-opus-5-5-high)` — Google (hybrid serving Opus)
4. `(opencode, opencode/claude-opus-5-5)` — OpenCode (serving Opus)
5. `(antigravity, gemini-4-neon-high)` — Google (native Neon)
6. `(opencode, opencode/gemini-4-neon)` — OpenCode (serving Neon)

If `claude` & `claude-msd` are exhausted and `antigravity` hits a model-scoped Opus quota (or threshold on Opus while Neon still has room), today's `preferred()` groups `(antigravity, gemini-4-neon-high)` at position 3 (Google's earliest position) — skipping `(opencode, opencode/opus)` at position 4!

**Fix in `HubState::preferred()`:**
- When evaluating a chain derived from `ModelRoutingConfig`, partition candidates into ordered **canonical-model groups** (all entries for `claude-opus-5-5`, then all entries for `gemini-4-neon`, …).
- Evaluate each canonical-model group completely in order:
  - Within a single canonical-model group, keep the existing same-company subscription grouping (so `claude` over threshold defers to sibling `claude-msd` under threshold before falling to third-party `antigravity`/`opencode`, and subscription switching still respects `ActiveSubscriptionHasQuota`).
  - Only move to the next canonical-model group (`gemini-4-neon`) when **no** runnable/eligible account remains in the current canonical-model group (`claude-opus-5-5`).
- Per-model quota windows (`u.blocks(Some(&e.model))`, `u.group_out(Some(&e.model), now)` in `chains.rs:708–737`) then exclude `(antigravity, claude-opus-5-5-high)` cleanly, allowing `(opencode, opencode/claude-opus-5-5)` to run next — and `(antigravity, gemini-4-neon-high)` only runs if `opencode` is also unavailable for Opus.

### 5.3 Context Window Checks & Standing (`hub.rs:1439, 3310`, `roles.rs:656`)

Today `hub.rs:3310` puts every `(instance_id, model)` from `saved_turn_chain` into `StateOracle.chosen`, and `hub.rs:1439` (`context_needed`) skips context-window checks for any entry in `chosen`.

**Fix:**
- For derived model-routing chains, `StateOracle.chosen` contains **only** explicit per-turn user picks/pins (`manual` at `hub.rs:3317`) — **not** auto-derived `(account, model)` pairs! Context-window checks therefore always run on derived entries, protecting against third-party or misconfigured endpoints with smaller windows.
- For `roles::standing` (`roles.rs:656`), a derived entry's `named` flag is `true` only if the user explicitly added that canonical model to `role_models` (for a customized role) — never for auto-prefilled models, so weak-model guards stay intact.

### 5.4 Reviewer Independence (`roles.rs:606–619, 801–841`)

Today `roles::class_of` (`roles.rs:606–619`) compares `account.driver.vendor()` before comparing models, so Claude Opus (`driver.vendor() == "anthropic"`) reviewed by Antigravity Opus (`driver.vendor() == "google"`) falsely reports `CrossProvider`! Additionally, `roles::reviewer_order` (`roles.rs:801–841`) can synthesize unranked models from `account.models`.

**Fix:**
- Upgrade `roles::class_of` and `classify` to parse both author and reviewer models through `canonical_model::parse_model`:
  - Same `canonical.slug` (e.g., `claude-opus-5-5` via Claude vs `claude-opus-5-5-high` via Antigravity or `opencode/claude-opus-5-5` via OpenCode) → **`FreshSession`**.
  - Same `canonical.vendor` (e.g., `anthropic`), different `canonical.slug` (e.g., `claude-opus-5-5` vs `claude-fable-5-2`) → **`CrossModel`**.
  - Different `canonical.vendor` (e.g., `anthropic` vs `openai` or `google`) → **`CrossProvider`**.
  - Unknown/empty author model → at most **`FreshSession`** (unchanged safety floor).
- When routing via `ModelRoutingConfig`, `reviewer_order` orders only the entries present in the derived Reviewer chain and **does not** synthesize unranked models from `account.models`. (Exact precedence between Reviewer role model order and independence sorting is an open Lawh choice in §9.)

---

## 6. Pre-Fill and Automatic Updates

### 6.1 Pre-Fill (Verified, Active, Signed-In Only)

When a role has no saved model order:
1. Collect eligible accounts: enabled, `InstanceState::Active`, and **authenticated** (`known_signed_in` for subscriptions; valid credential for API accounts if included by Lawh choice; reachable for local).
2. Collect each eligible account's verified canonical models (`CatalogSource::Live` or `CachedStale`, plus `Builtin` for signed-in Claude Code). Exclude weak models (`suggestions::weak_model`) and `Failed`/`Unsupported` accounts.
3. Filter `roles/suggestions.json` (`SuggestionTable::shipped()`) for each role to models present in that verified set, preserving table order.
4. For `reviewer`, if multiple verified models match, place a model whose `canonical.vendor` differs from `developer`'s #1 model first.
5. Seed `provider_accounts` and `third_party_providers` from configured accounts in registration order.

### 6.2 Auto-Update Triggers

| Event | Action on `ModelRoutingConfig` |
|---|---|
| **Account registered** | Append to `provider_accounts[group]` and (if multi-vendor) `third_party_providers`. Background discovery runs immediately. |
| **Catalog refreshed** | If a native account newly verifies a non-native model (e.g., Antigravity verifying Opus), append its provider key to `third_party_providers` if absent. Re-run pre-fill for **uncustomized** roles only (never modify roles in `customized_roles`). Recompute derived chains. |
| **Account removed** | Remove `instance_id` from `provider_accounts` (and prune empty third-party provider key if no accounts remain). Keep `role_models` intact; recompute derived chains and emit unserved warnings. |
| **Account enabled / disabled** | Keep order in `provider_accounts`; recompute derived chains immediately. |
| **User edits a role** | Add role to `customized_roles`. |

---

## 7. Migration of Saved Chains & Flat-Ranking Writers

### 7.1 One-Time Startup Migration (`ProviderHub::open`)

When `!state.routing.migrated` and `!state.chains.chains.is_empty()`:

1. **Inspect primary AND secondary chains:** Walk all global saved chains across every `WorkRole` and all of its `routing_roles` (e.g., `developer` covers `implementer`, `debugger`, `repairer`, `devops`; `architect` covers `architect`, `planner`; `reviewer` covers `reviewer`, `security`; `lead` covers `researcher`, `analyst`, `triager`).
2. **Derive `provider_accounts` and `third_party_providers`:** Record first-seen native accounts per company and first-seen third-party providers (plus per-provider accounts) across chains in priority order (`chat → developer → architect → reviewer → tester → lead → writer → ux_designer`), appending any remaining live accounts.
3. **Derive `role_models`:** For each `WorkRole`, start from its primary chain (`routing_roles[0]`), mapping each `(instance_id, model)` to its `CanonicalModelId::slug` (resolving empty `""` via `account.default_model` or first verified/built-in model), deduplicating while preserving order. If any secondary routing role had different models or order, record those differences in `migration_notice.adjusted_roles` (and preserve secondary-only models only if noted or unified cleanly).
4. **Preserve entry restrictions (`allow_roles` / `deny_roles`) & `SwitchPolicy`:**
   - Translate any entry-level `allow_roles` / `deny_roles` on migrated `ChainEntry`s into the affected role's `SwitchPolicy.role_models` (`allow` / `deny`) so no role restriction is silently dropped.
   - Keep `SwitchPolicy` (`mode`, `preemptive_threshold_pct`, `auto_return_on_recovery`) verbatim.
5. **Preserve project/task/phase chains:** Any chain with `scope.project.is_some()`, `scope.task_type.is_some()`, or `scope.phase.is_some()` remains untouched in `ChainConfig.chains` and continues winning via `ChainScope::specificity()` at runtime.
6. **Mark customized & save atomically:** Add every migrated role to `customized_roles`, set `migrated = true`, persist atomically, and emit `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED`.

### 7.2 Updating All Flat-Ranking Writers

All existing code paths that write flat chains must be updated so nothing mutates `ChainConfig.chains` out from under `ModelRoutingConfig`:

- **`crates/tamma-providers/src/hub.rs:7208` (`offer_accounts_locked`):** Replace direct flat `roles::offer_accounts` mutations with `ModelRoutingConfig` auto-updates (recomputing derived chains from `ModelRoutingConfig`).
- **`apps/desktop/src/lib/settings/rolesPrompt.svelte.ts:166` (`useSuggested`):** Switch from `roles_set` with flat entries to `provider.routing.set` saving the pre-filled model order.
- **`crates/tamma-cli/src/unattended.rs:406`:** Update unattended setup to accept/save `ModelRoutingConfig` via `provider.routing.set` (and keep `provider.roles.set` either translating cleanly or rejecting stale flat writes once migrated, documented clearly for CLI compatibility).

---

## 8. IPC, Authorization & DCB Events

### 8.1 JSON-RPC Methods & Governance (`crates/tammad/src/ipc/`)

- **`provider.routing.get`:** Returns `revision`, `role_models`, `customized_roles`, `provider_accounts`, `third_party_providers`, per-role `resolved` (`model_accounts`, `warnings`), `available_models` (verified canonical models + cost info), and `migration_notice`.
- **`provider.routing.set`** (CAS on `expected_revision`): Updates `role_models`, `provider_accounts`, `third_party_providers`, and/or per-role `rules`; recomputes derived chains atomically.
- **`provider.routing.migration.dismiss`:** Clears `migration_notice`.
- **`provider.accounts.models.refresh_all`:** Triggers immediate discovery for all enabled accounts.
- **Desktop-session-only authorization (`crates/tammad/src/ipc/governance.rs:324–328`):** Add `"provider.routing.set"` and `"provider.routing.migration.dismiss"` to the Desktop-only gate alongside `"provider.roles.set" | "provider.routing.chain.set" | "provider.routing.chain.remove"`, ensuring agents and unauthorized clients can never modify routing.

### 8.2 DCB Events (`crates/tamma-providers/src/events.rs`)

No secrets, emails, or machine paths ever appear in payloads.

| Event Type | Trigger | Key Payload Fields |
|---|---|---|
| `PROVIDER.ACCOUNT.MODELS_REFRESHED` (enriched) | Discovery finishes | `provider_instance_id`, `accountId`, `status`, `modelCount`, `verifiedModelCount`, `canonicalModelCount`, `catalogSource`, `discoveryError`, `discoveryFailureKind`, `changed`, `configGeneration` |
| `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED` (new) | Discovery fails or returns empty | `provider_instance_id`, `accountId`, `failureKind`, `reason`, `retainedCachedCount`, `consecutiveFailures`, `attemptAtMs` |
| `PROVIDER_FAILOVER.MODEL_ROUTING.UPDATED` (new) | Any of the 3 lists changes | `revision`, `source` (`user` \| `auto_add` \| `catalog_refresh` \| `account_removed`), `changedSections`, `warningCount` |
| `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED` (new) | One-time startup migration | `revision`, `migratedRoles`, `companyGroups`, `thirdPartyProviders`, `adjustedRoles` |
| `PROVIDER_FAILOVER.CHAIN.UPDATED` (existing) | Derived chains change | Existing payload shape unchanged |

---

## 9. Desktop UI & Proposals (Not in Scope)

### 9.1 Desktop Settings UI (`apps/desktop`)

- **`RolesPanel.svelte`:** Reads `provider.routing.get`. Edits model-only lists per role (drag + keyboard arrows), displays read-only computed account trails per model, shows inline unserved-model warnings, discovery-failure summary banner, and dismissible migration notice.
- **`ProvidersSettingsPanel.svelte`:** Groups native accounts by company with per-company reordering; shows a **Third-party providers** section ordered by provider (with per-provider account ordering when a provider has >1 account); shows per-account catalog status badge (`Live`, `Built-in`, `Stale`, `Unsupported`, `Discovery failed`) + Refresh / Refresh all.
- **Live updates:** Refreshes automatically on `MODELS_REFRESHED`, `MODELS_DISCOVERY_FAILED`, and `MODEL_ROUTING.UPDATED` unless the user has unsaved edits.

### 9.2 Proposals (Not in Scope — Deferred)

- Per-role reasoning effort selectors (`RoleModelEntry.effort`).
- Passive Claude model learning from completed turns' `actualModel`.
- Clickable account chips in Roles jumping to Accounts.
- Auto-appending newly discovered models into already-customized roles.

---

## 10. Open Design Choices for Owner Decision (Lawh)

1. **Hybrid providers (e.g., Antigravity serving Google Neon and Anthropic Opus):** Show Antigravity in Google's native group AND in the Third-party providers list (recommended) vs. implicit hybrid priority ahead of third-party vs. explicit opt-in toggle.
2. **Multiple accounts of one third-party provider (e.g., two OpenCode accounts):** One provider slot in the third-party order with its own account order inside OpenCode (recommended) vs. individual accounts in the third-party list vs. round-robin/least-used inside the provider.
3. **Paid API accounts & project-restricted accounts in auto-routing / pre-fill:** Subscriptions only in pre-fill; paid API keys and project-restricted accounts opt-in when added to company/third-party order (recommended) vs. include paid API keys after all subscriptions automatically vs. include all active accounts unconditionally.
4. **Removing a role's last model:** Allow saving with a prominent warning banner and suspend runs for that role until a model is added (recommended) vs. block saving an empty role list vs. fall back to pre-fill automatically.
5. **Role model order vs reviewer independence precedence:** Keep Reviewer's ranked models only — within them, prefer `CrossProvider` → `CrossModel` → `FreshSession` over the author's canonical model/vendor without injecting unranked models (recommended) vs. strictly follow Reviewer's model order with a warning when #1 matches the author vs. allow synthesizing another ranked model from the same account.
6. **Scheduled discovery cadence & failure retention:** 6h TTL (startup + 5m scheduler tick), 5m → 15m → 60m failure backoff, retain `cached_stale` live catalog on transient error (recommended) vs. 24h TTL without short retry backoff vs. clear catalog on failure (fail-closed).
7. **Built-in vs failed catalogs in routing:** Allow verified `Live`, `CachedStale`, and signed-in Claude `Builtin` catalogs in routing; exclude `Failed` and `Unsupported` accounts unless user sets an explicit custom/default model (recommended) vs. strict fail-closed on `CachedStale` too vs. include `known_models` silently.
8. **Settings UI layout:** Keep existing **Roles** + **Accounts** pages under **Settings → AI accounts** (recommended) vs. split into three tabs (**Roles**, **Companies**, **Third-party**) vs. one unified **Model routing** page.
9. **Legacy chain migration:** Automatic one-time migration on startup with dismissible notice for any adjusted secondary chains/restrictions (recommended) vs. silent migration unless unmappable vs. manual opt-in "Upgrade" button.
