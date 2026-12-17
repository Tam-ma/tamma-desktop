# Model Routing — Architecture & Design

**Status:** Proposed design (pending owner review)  
**Owner:** Epic D13  
**Related:** [Model routing spec](../spec/MODEL-ROUTING.md) · [Multi-account providers & failover](./MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md) · [Epic D13 plan](../stories/epic-D13/README.md)

## 1. Overview

TammaDesktop's turn runtime, admission checks, quota failover, and context handoff already operate on a flat `ProviderChain` (`Vec<ChainEntry>` of `(instance_id, model)` pairs) in [`crates/tamma-providers/src/chains.rs`](../../crates/tamma-providers/src/chains.rs).

Instead of storing and editing flat `(instance_id, model)` lists per role, we introduce a higher-level configuration (`ModelRoutingConfig`) with three small lists:

1. **Role model order:** `role -> [CanonicalModel]`
2. **Native company account order:** `company (vendor) -> [ProviderInstanceId]`
3. **Third-party provider order:** `[ProviderInstanceId]`

A pure resolver combines these three lists with each account's discovered model catalog to derive the flat `ProviderChain` that `chains::evaluate`, `ProviderHub::select`, and turn execution already consume. The runtime execution loop barely changes.

```text
  Discovered catalogs (per account, refreshed on add/login/startup/schedule)
          │
          ▼
  Canonical Model Index   (raw provider model id ──▶ vendor + family + version + variant)
          │
          ├── Role model order         (role ──▶ [canonical model])
          ├── Company account order    (vendor ──▶ [instance_id])
          └── Third-party order        ([instance_id])
          │
          ▼  (pure function: resolve_role_chain)
  Derived ProviderChain (flat Vec<ChainEntry>) + Vec<RoutingWarning>
          │
          ▼  (unchanged runtime)
  chains::evaluate ──▶ ProviderHub::select ──▶ failover / handoff / turn dispatch
```

---

## 2. Canonical Model Identity and Mapping Table

### 2.1 Why a Canonical Identity Is Needed

Each driver formats model IDs differently. Today, `pricing::normalize_model` (`crates/tamma-providers/src/pricing.rs`) only strips provider prefixes, `[1m]`, dates, and `-latest`, while `roles::same_model` (`crates/tamma-providers/src/roles.rs`) uses substring matching. Neither preserves structured `(vendor, family, version)` identity or separates effort/variant suffixes cleanly for reverse lookup back to a provider's wire ID.

### 2.2 Data Model (`crates/tamma-providers/src/canonical_model.rs`)

```rust
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CanonicalModelId {
    /// Owning model vendor / native company (e.g. "anthropic", "openai", "google", "moonshot", "zhipu", "local").
    pub vendor: String,
    /// Model family within the vendor (e.g. "claude-opus", "claude-sonnet", "gpt-sol", "gemini-neon", "kimi-k").
    pub family: String,
    /// Normalized version string when present (e.g. "5.5", "6.2", "4", "3.1-pro", "5.3").
    pub version: Option<String>,
    /// Stable canonical slug used in storage, UI keys, and pricing lookups (e.g. "claude-opus-5-5", "gemini-4-neon").
    pub slug: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelVariant {
    /// Reasoning effort suffix when encoded in the provider model ID.
    pub effort: Option<ReasoningEffort>, // minimal | low | medium | high | xhigh | max
    /// Optional context tag (e.g. "1m" from "[1m]").
    pub context_tag: Option<String>,
    /// Optional speed/mode tag (e.g. "highspeed", "fast").
    pub mode_tag: Option<String>,
    /// Optional release date suffix stripped during normalization (e.g. "20250929").
    pub release_date: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedModel {
    pub canonical: CanonicalModelId,
    pub variant: ModelVariant,
    /// Exact provider-native ID to send on turn dispatch (e.g. "opencode/claude-opus-5-5").
    pub provider_id: String,
}
```

### 2.3 Normalization Pipeline

Given `(raw_model_id, account_driver)` and the shipped `Pricing` + `aliases.json` table:

1. **Trim & lowercase** a working copy; keep original `raw_model_id` as `provider_id`.
2. **Extract context tag:** strip `[1m]` (or `[<tag>]`) into `variant.context_tag`.
3. **Strip routing prefix:** split on the last `/` (e.g. `opencode/claude-opus-5-5` → prefix `opencode`, base `claude-opus-5-5`; `openrouter/anthropic/claude-opus-5-5` → prefix `anthropic`, base `claude-opus-5-5`). Remember the prefix as a vendor hint for unknown models.
4. **Extract trailing variant/effort suffixes** (in order, repeating if stacked):
   - Effort: `-xhigh`, `-max`, `-high`, `-medium`, `-low`, `-minimal` → `variant.effort`
   - Mode: `-highspeed` (only when not a distinct priced model, or preserved as variant)
   - Release date / tag: `-YYYYMMDD`, `-YYYY-MM-DD`, `-latest` → `variant.release_date`
5. **Resolve aliases via shipped table** (`pricing/prices.json` + `pricing/aliases.json`):
   - `opus` → `claude-opus-5-5`
   - `sonnet` → `claude-sonnet-5-5`
   - `haiku` → `claude-haiku-5-5`
   - `fable` → `claude-fable-5-2`
   - `k3` → `kimi-k3`, `k3.1-pro` → `kimi-k3.1-pro`
6. **Parse `(vendor, family, version)`:**
   - Known models match the table's `provider` as `vendor` (e.g. `anthropic`, `openai`, `google`, `moonshot`, `zhipu`) and structured `(family, version)` parser rules (`claude-<tier>-<ver>`, `gpt-<ver>-<line>`, `gemini-<ver>-<line>`, `kimi-k<ver>`, `glm-<ver>`).
   - Unknown hosted models derive `vendor` from known prefixes (`anthropic/`, `openai/`, `google/`, `moonshotai/`, `zhipu/`, `deepseek/`) or the owning driver's `DriverKind::vendor()`, with `family = base_slug`, `version = None`.
   - Local models (`Ollama`, `LmStudio`, `local_endpoint`) always use `vendor = "local"` and `slug = base_slug` so a local `claude-opus-5-5` never impersonates Anthropic's hosted Claude Opus (consistent with `suggestions.rs:386`).

### 2.4 Mapping Table (Provider Wire ID → Canonical Identity)

| Provider / Driver | Raw Wire ID | Canonical `slug` | `vendor` (Native Co.) | `family` | `version` | Extracted `variant` |
|---|---|---|---|---|---|---|
| `ClaudeAgent` | `claude-opus-5-5` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | none |
| `ClaudeAgent` | `opus` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | none (alias) |
| `ClaudeAgent` | `claude-opus-5-5[1m]` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | `context_tag: 1m` |
| `ClaudeAgent` | `claude-sonnet-5-5` / `sonnet` | `claude-sonnet-5-5` | `anthropic` | `claude-sonnet` | `5.5` | none |
| `ClaudeAgent` | `claude-fable-5-2` / `fable` | `claude-fable-5-2` | `anthropic` | `claude-fable` | `5.2` | none |
| `AnthropicApi` | `claude-opus-5-5-20260801` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | `release_date: 20260801` |
| `Antigravity` | `claude-opus-5-5-high` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | `effort: high` |
| `Antigravity` | `claude-opus-5-5-medium` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | `effort: medium` |
| `Antigravity` | `gemini-4-neon-high` | `gemini-4-neon` | `google` | `gemini-neon` | `4` | `effort: high` |
| `Antigravity` | `gemini-4-carbon-medium` | `gemini-4-carbon` | `google` | `gemini-carbon` | `4` | `effort: medium` |
| `Codex` | `gpt-6.2-astra` | `gpt-6.2-astra` | `openai` | `gpt-astra` | `6.2` | none |
| `Codex` | `gpt-6.2-sol` | `gpt-6.2-sol` | `openai` | `gpt-sol` | `6.2` | none |
| `OpenAiApi` | `gpt-6.2-sol-2026-09-01` | `gpt-6.2-sol` | `openai` | `gpt-sol` | `6.2` | `release_date: 2026-09-01` |
| `OpenCode` | `opencode/claude-opus-5-5` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | none |
| `OpenCode` | `anthropic/claude-opus-5-5` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | none |
| `OpenCode` | `google/gemini-4-neon` | `gemini-4-neon` | `google` | `gemini-neon` | `4` | none |
| `OpenRouter` | `anthropic/claude-opus-5-5` | `claude-opus-5-5` | `anthropic` | `claude-opus` | `5.5` | none |
| `OpenRouter` | `google/gemini-4-neon` | `gemini-4-neon` | `google` | `gemini-neon` | `4` | none |
| `AcpRegistry(kimi-code)` | `kimi-code/k3.1-pro` | `kimi-k3.1-pro` | `moonshot` | `kimi-k` | `3.1-pro` | none |
| `AcpRegistry(glm-acp-agent)` | `glm-4.7` / `zhipu/glm-4.7` | `glm-4.7` | `zhipu` | `glm` | `4.7` | none |
| `Ollama` | `qwen2.5:7b` | `local:qwen2.5:7b` | `local` | `qwen2.5:7b` | none | none |

### 2.5 Selecting a Provider Wire ID When Multiple Variants Match

When one account advertises multiple wire IDs for the same canonical model (for example, Antigravity lists `claude-opus-5-5-medium` and `claude-opus-5-5-high`, or Claude Code lists both `opus` and `claude-opus-5-5`), the resolver selects deterministically:

1. If the role's model entry specifies a preferred `effort`, pick the matching effort variant if present.
2. Otherwise prefer a full exact ID without an effort suffix (`claude-opus-5-5`) over a bare alias (`opus`).
3. If the provider only exposes effort-suffixed IDs (such as Antigravity), pick in preference order: `medium` → `high` → `low` → `xhigh` → `minimal` → first listed (subject to Lawh decision on default effort preference).
4. Prefer the non-dated ID over a dated snapshot; if only dated snapshots exist, pick the newest date.

---

## 3. Model Discovery Audit & Target Design (P0)

### 3.1 Current State Audit (Verified in Source Code)

| Driver | Source Location | Current Mechanism | Gaps Found in Audit |
|---|---|---|---|
| **Claude (`claudeAgent`)** | `drivers/claude.rs:1651` | Returns hardcoded `MODEL_ALIASES` (`catalog_is_builtin() == true`). No quiet CLI model-list subcommand exists. | Does not learn newly released models reported by live completed turns (`actualModel`). |
| **Codex (`codex`)** | `drivers/codex.rs:2297` | Paged `model/list` RPC on `codex app-server` (up to 8 pages). | Returns `Ok(vec![])` if response has no recognized model keys instead of an explicit parse/empty error. Needs fixture tests covering multi-page responses, empty responses, and auth failure. |
| **Antigravity (`antigravity`)** | `drivers/acp.rs:1796` | Runs `agy models` (tab-separated) for default account; falls back to ACP `initialize` (`_meta.models`) then `session/new` (`configOptions` / `availableModels` + grace window). | If `agy models` fails or outputs an unexpected format, it silently falls through without preserving the failure reason. Separate accounts (`needs_file_sign_in`) skip `agy models`. Needs fixtures for both `agy models` (with Opus + Neon effort variants) and ACP `session/new`. |
| **OpenCode (`opencode`)** | `drivers/extra_harnesses.rs:1619` | Runs `opencode models`, keeps lines containing `/`. | Exits 0 with header/unrecognized lines or empty stdout → returns `Ok(vec![])` silently. Non-zero exit maps everything to `Unavailable` instead of distinguishing auth failure vs missing binary vs parse error. Needs fixtures. |
| **ACP Registry (`acpRegistry:kimi-code`, `acpRegistry:glm-acp-agent`, etc.)** | `drivers/acp.rs:1796`, `probers.rs:450` | ACP `initialize` (`_meta.models`) → `session/new` (`configOptions` category `model`, or `models.availableModels`) + `settled_models` grace wait. | Good foundation; needs fixture coverage per real registry agent (`kimi-code`, `glm-acp-agent`), explicit parse error distinction vs `Unsupported`, and verification that `kimi-code/kimi-for-coding` routing aliases don't hide real model IDs. |
| **HTTP APIs (`openrouter`, `anthropicApi`, `openaiApi`, `ollama`, `lmstudio`)** | `drivers/http_api.rs:2207` | `GET /v1/models` (`data[].id`) or Ollama `GET /api/tags` (`models[].name`). | If HTTP 200 returns JSON missing the expected array key (`data`/`models`), `catalog_ids` silently returns `vec![]` instead of a parse error. `MAX_CATALOG_MODELS = 500` in `hub.rs:10178` truncates OpenRouter's large catalog in arbitrary order, risking dropping frontier models. |
| **Pi (`pi`)** | `drivers/extra_harnesses.rs:1619` | Runs `pi --list-models`, parses via `detect::pi_models`. | Already distinguishes empty (`AuthExpired`) and unparseable (`Unknown`); add fixture tests. |
| **Cursor / Gemini CLI (`cursor`, `gemini`)** | `drivers/extra_harnesses.rs:1623` | Returns `Unsupported("no model catalog command")`, falls back to `known_models`. | Document clearly as `catalog_source: "builtin"` or `unsupported` with no silent empty list; audit if `gemini` or `cursor-agent` exposes a quiet list flag. |

### 3.2 Target Discovery Rules (No Silent Empty Lists)

1. **Strict driver contract:** `discover_models` must return `Err(ProviderError)` whenever:
   - the command/endpoint fails (classified as `AuthExpired`, `Unavailable`, `RateLimited`, `CannotRun`, `Unsupported`),
   - the response body or stdout cannot be parsed (`ErrorKind::Unknown` with a sanitized parse failure code),
   - the parsed list contains zero valid model IDs (`DiscoveryFailure::Empty`).
2. **Catalog source tracking on `ProviderInstance`:**
   Replace ambiguous `catalog_builtin: bool` semantics (while keeping `catalog_builtin` serialized for backwards compatibility) with explicit metadata:
   - `catalog_source`: `"live" | "builtin" | "cached_stale" | "failed"`
   - `last_discovery_attempt_ms: Option<i64>`
   - `discovered_at_ms: Option<i64>` (last **successful** discovery)
   - `discovery_error: Option<String>` (plain-English Tamma message, never raw stderr/paths/tokens)
   - `discovery_failure_kind: Option<String>` (`empty`, `parse_failed`, `auth_expired`, `unavailable`, `rate_limited`, `cannot_run`, `unsupported`, `not_prepared`)
   - `consecutive_discovery_failures: u32` (drives retry backoff)
3. **Retention on transient failure:**
   When a live refresh fails for an account that already has a prior live catalog (`discovered_at_ms.is_some() && !models.is_empty()`), Tamma keeps the prior `models`, sets `catalog_source = "cached_stale"`, records `discovery_error`, and emits `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED`. An account never silently drops to an empty catalog on a transient network or CLI hiccup.
4. **OpenRouter & large catalogs (`MAX_CATALOG_MODELS`):**
   Before applying the 500-model cap in `sanitize_catalog`, prioritize: (a) models currently referenced by any role or `custom_models`/`default_model`, (b) models recognized in the shipped price/suggestion tables, then (c) remaining discovered models in provider order.
5. **Passive model learning for built-in catalogs (Claude Code):**
   When a completed turn reports an `actualModel` (`PROVIDER_RUN.FINISH.SUCCEEDED`) on a `builtin`-catalog account (such as Claude Code), and it passes `safe_model_metadata`, append it to the account's learned catalog so newly released Claude models appear automatically without a paid probe.

### 3.3 When Discovery Runs

| Trigger | Where | Behavior |
|---|---|---|
| **Account added** | `ProviderHub::register` | Spawns background discovery immediately (non-blocking registration, already tested in `account_models.rs`). Triggers routing auto-update on completion. |
| **Sign-in completed / auth transition** | `ProviderHub::login` / `detect` | Triggers immediate refresh when auth transitions to authenticated. |
| **Daemon startup** | `tammad/src/daemon.rs:1345` (`refresh_stale_catalogs`) | Refreshes enabled accounts with empty catalog, prior discovery error, or `age >= 6h`. |
| **Scheduled background loop (NEW)** | `tammad/src/daemon.rs` | Periodic Tokio interval (every 15 minutes) calling `hub.refresh_due_catalogs()`. Refreshes healthy accounts past 6h TTL and failed accounts using exponential backoff (`5m → 15m → 60m`, capped at `60m`). Respects daemon shutdown cancellation token and per-account `catalog_locks`. |
| **Manual user action** | `provider.account.models.refresh` (single) and `provider.accounts.models.refresh_all` (all) | Forces immediate refresh regardless of TTL, serialized via `catalog_locks`. |

---

## 4. Data Shape and Storage

All provider state continues to live in `TAMMA_HOME/providers/state.json` (atomically persisted via `persist::write_atomic` under `ProviderHub`'s lock, matching `hub.rs:5`).

### 4.1 `ModelRoutingConfig` (Stored inside `HubState` alongside `chains: ChainConfig`)

```rust
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelRoutingConfig {
    /// Schema version (1 for initial 3-list model routing).
    #[serde(default)]
    pub version: u32,
    /// True once one-time migration from legacy flat chains has completed.
    #[serde(default)]
    pub migrated: bool,
    /// List 1: per work role (`chat`, `developer`, `tester`, `architect`, `reviewer`, `writer`, `ux_designer`, `lead`)
    /// ordered list of canonical models (no accounts).
    #[serde(default)]
    pub role_models: BTreeMap<String, Vec<RoleModelEntry>>,
    /// List 2: per native company/vendor (`anthropic`, `openai`, `google`, `moonshot`, `zhipu`, `local`, ...)
    /// ordered list of account instance IDs.
    #[serde(default)]
    pub company_accounts: BTreeMap<String, Vec<ProviderInstanceId>>,
    /// List 3: ordered list of accounts that may serve other companies' models
    /// (dedicated third-party providers + hybrid native providers advertising other vendors' models).
    #[serde(default)]
    pub third_party_order: Vec<ProviderInstanceId>,
    /// Models already offered to each role (canonical slugs), so models explicitly removed by
    /// the user are never re-added by auto-update on later refreshes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_model_offers: BTreeMap<String, BTreeSet<String>>,
    /// One-time migration summary notice (cleared once the user dismisses or saves routing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_notice: Option<RoutingMigrationNotice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleModelEntry {
    /// Canonical model slug (e.g. "claude-opus-5-5", "gemini-4-neon").
    pub canonical_model: String,
    /// Optional effort preference (e.g. "high", "medium"); None uses provider default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
}
```

### 4.2 Concurrency & Synchronization with `ChainConfig`

- `ChainConfig.revision` remains the single optimistic-concurrency (CAS) revision for all routing mutations.
- Whenever `ModelRoutingConfig` or any account's enabled state, registration, removal, or discovered catalog changes, the hub recomputes the derived `ProviderChain` for every work role and stores/caches it in `ChainConfig.chains` (`desktop-<routing_role>`).
- Existing `SwitchPolicy` (`mode`, `preemptive_threshold_pct`, `auto_return_on_recovery`, per-role `role_models` allow/deny rules) continues to live on `ChainConfig` and is preserved across every recomputation.
- **Why keep `ChainConfig.chains` materialized?** Every existing consumer — `ProviderHub::select`, `ProviderHub::simulate`, `ProviderHub::run_turn`, `chains::evaluate`, mobile read views, CLI `tamma accounts` — keeps reading `ChainConfig` with zero breaking changes!

---

## 5. Pure Resolver: Deriving the Flat `ProviderChain`

The resolver lives in a pure module (`crates/tamma-providers/src/model_routing.rs`) with zero I/O, no locks, and deterministic output.

### 5.1 Inputs and Outputs

```rust
pub struct ResolvedRoleChain {
    /// Flat (account, model) chain consumed by chains::evaluate and runtime failover.
    pub chain: ProviderChain,
    /// Per-model breakdown shown read-only in Settings → Roles.
    pub model_accounts: Vec<ModelAccountBreakdown>,
    /// Visible warnings (e.g. model in role served by zero enabled accounts).
    pub warnings: Vec<RoutingWarning>,
}
```

### 5.2 Resolution Algorithm

For a given `WorkRole`, `ModelRoutingConfig`, `Registry`, `Pricing`, and `SwitchPolicy`:

1. Build a `CatalogIndex` across all live (`state != Removed`) accounts:
   - For each account, parse every model in `account.models` (plus `custom_models` and `default_model`) into `ParsedModel` entries indexed by `canonical.slug`.
   - Classify each account as:
     - **Native** for `account.driver.vendor()` (except dedicated multi-vendor drivers `OpenCode`, `OpenRouter`, `Pi`, `Cursor`, which are never native to Anthropic/OpenAI/Google/Moonshot/Zhipu).
     - **Third-party eligible** if the driver is a multi-vendor provider OR if its discovered catalog contains at least one model whose `canonical.vendor != account.driver.vendor()` (for example, Antigravity advertising `claude-opus-5-5-high`).
2. Iterate through `routing.role_models[work_role.id]` in order. For each `RoleModelEntry { canonical_model, effort }`:
   - Determine the model's owning `native_vendor` (from `CanonicalModelId::vendor`).
   - **Step A — Native accounts first:**
     Walk `routing.company_accounts[native_vendor]`, followed by any enabled native accounts of `native_vendor` not yet listed (sorted deterministically by `created_at_ms`, then `instance_id`).
     For each enabled, non-removed account that serves `canonical_model` (using §2.5 variant selection):
     - Emit `ChainEntry { instance_id, model: selected_provider_id, tier: None, allow_roles: vec![], deny_roles: vec![] }`.
     - Record in `emitted_accounts_for_model`.
   - **Step B — Third-party providers next:**
     Walk `routing.third_party_order`, followed by any other enabled third-party-eligible accounts not yet listed (sorted deterministically).
     For each enabled, non-removed account not already in `emitted_accounts_for_model` that serves `canonical_model`:
     - Emit `ChainEntry { instance_id, model: selected_provider_id, .. }`.
   - **Step C — Unserved model handling:**
     If neither Step A nor Step B emitted any entry for `canonical_model`:
     - Omit the model from `ProviderChain.entries`.
     - Push `RoutingWarning::ModelUnserved { role, canonical_model, reason }` where `reason` distinguishes:
       - `NoProviderOffers` (no configured account lists it),
       - `AllServingAccountsDisabled` (an account lists it, but is disabled),
       - `DiscoveryFailed` (a likely provider failed discovery and has no catalog).
3. Deduplicate `(instance_id, model)` pairs preserving first occurrence (guarding against accidental duplicate model entries in a role).
4. Attach the role's existing `SwitchPolicy` and return `ResolvedRoleChain`.

### 5.3 Concrete Walkthrough

Suppose the user has:
- **Claude accounts (native order):** `claude` → `claude-msd` → `claude-Hamza` (all offer `claude-opus-5-5`)
- **Antigravity (native Google, also offers Opus):** `antigravity` (offers `gemini-4-neon-high`, `claude-opus-5-5-high`)
- **OpenCode (third-party):** `opencode` (offers `opencode/claude-opus-5-5`, `opencode/gemini-4-neon`)
- **Third-party order:** `antigravity` → `opencode`
- **Orchestrator role models:** `claude-opus-5-5` → `gemini-4-neon`

The pure resolver outputs `ProviderChain.entries`:
1. `(claude, claude-opus-5-5)` — native Anthropic #1
2. `(claude-msd, claude-opus-5-5)` — native Anthropic #2
3. `(claude-Hamza, claude-opus-5-5)` — native Anthropic #3
4. `(antigravity, claude-opus-5-5-high)` — third-party #1 for Opus
5. `(opencode, opencode/claude-opus-5-5)` — third-party #2 for Opus
6. `(antigravity, gemini-4-neon-high)` — native Google #1
7. `(opencode, opencode/gemini-4-neon)` — third-party #2 for Neon (`antigravity` already emitted as native!)

Now trace runtime failover via unchanged `chains::evaluate`:
- `claude` hits weekly quota → `chains::evaluate` marks entry 1 `QuotaExhausted` → selects entry 2 `claude-msd` (same company, native).
- `claude-msd` and `claude-Hamza` both hit quota → selects entry 4 `antigravity` (`claude-opus-5-5-high`, third-party for Opus).
- `antigravity` hits quota on Opus → selects entry 5 `opencode` (`opencode/claude-opus-5-5`).
- All Opus accounts unavailable → selects entry 6 `antigravity` (`gemini-4-neon-high`).

### 5.4 Compatibility with Existing Guards

- **Same-company subscription guard (`chains.rs:586`):** Native subscription accounts of the same company are contiguous at the start of each model's slice. Moving from `claude` to `claude-msd` requires real exhaustion or crossing threshold, exactly as specified in `MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md` §0.2.
- **Weak-model guard (`suggestions.rs:492`):** Weak/local models are never pre-filled or auto-appended into roles; if a user explicitly adds one to a role, `chains::evaluate` and turn routing honor their explicit ranking.
- **Reviewer independence (`roles.rs:514`):** `same_model` upgrades to compare `CanonicalModelId::slug`, eliminating false positives/negatives across `claude-opus-5-5`, `claude-opus-5-5-high`, and `opencode/claude-opus-5-5`.

---

## 6. Pre-Fill and Automatic Updates

### 6.1 Pre-Fill Algorithm

When `routing.role_models` has no saved order for a role (fresh install or reset):
1. Compute the set of all canonical models offered by at least one enabled, active account (excluding weak models).
2. Read the role's preferred families from `roles/suggestions.json` (`SuggestionTable::shipped()`).
3. Keep only models matching a preferred family that are actually offered by an account, in the table's listed/cheapest order.
4. For `reviewer`, keep the reviewer-independence preference: if multiple models are available, rank a model from a different vendor than `developer`'s #1 model first.
5. Append remaining offered non-weak canonical models (cheapest or vendor-grouped fallback) only if the role's primary list would otherwise be empty.
6. Populate `company_accounts` with each company's accounts in registration order, and `third_party_order` with hybrid + multi-vendor accounts in registration order.

### 6.2 Auto-Update Triggers

| Event | Action on `ModelRoutingConfig` |
|---|---|
| **Account registered** | Append `instance_id` to `company_accounts[vendor]` (for native drivers) and to `third_party_order` (for multi-vendor drivers). Wait for background discovery to finish before updating role models. |
| **Account catalog refreshed** | If a native account newly advertises another vendor's model (e.g. Antigravity advertising Opus), append it to `third_party_order` if not already present. For each newly discovered non-weak canonical model `M` matching a role's suitability table and not in `role_model_offers[role]`, append `M` to `role_models[role]` and record `M` in `role_model_offers[role]`. Recompute derived `ProviderChain`s. |
| **Account removed** | Remove `instance_id` from `company_accounts` and `third_party_order`. Keep `role_models` intact; recompute derived `ProviderChain`s so any newly unserved model emits a `RoutingWarning::ModelUnserved`. |
| **Account disabled / enabled** | Keep account order in `company_accounts` / `third_party_order` (so re-enabling restores its slot). Recompute derived `ProviderChain`s immediately. |
| **User edits role models** | Record every currently offered canonical model in `role_model_offers[role]` so models the user removed are never re-added automatically. |

---

## 7. Migration of Existing Saved Chains

On `ProviderHub::open`, if `!state.routing.migrated` and `!state.chains.chains.is_empty()`:

1. **Derive `company_accounts`:** Walk existing global role chains in canonical role priority (`chat` → `developer` → `architect` → `reviewer` → `tester` → `lead` → `writer` → `ux_designer`). For each entry whose account is native to its model's vendor, record `instance_id` in `company_accounts[vendor]` in first-seen order. Append any remaining live native accounts in registration order.
2. **Derive `third_party_order`:** Walk the same chains; for each entry whose account serves a model from another vendor (or is a multi-vendor driver), record `instance_id` in `third_party_order` in first-seen order. Append remaining third-party/hybrid accounts.
3. **Derive `role_models`:** For each `WorkRole`, read its saved primary chain (`desktop-<routing_roles[0]>`). Map each `(instance_id, model)` to its `CanonicalModelId::slug` (if `model` is empty `""`, resolve via `account.default_model`, else the account's first offered model). Deduplicate while keeping first-seen order.
4. **Seed `role_model_offers`:** Mark all currently offered models as offered for every migrated role so migration never unexpectedly appends new models.
5. **Preserve policies & project chains:** Keep `SwitchPolicy` (`mode`, `preemptive_threshold_pct`, `auto_return_on_recovery`, `role_models` allow/deny) untouched. Any project-scoped custom chains (`scope.project.is_some()`) remain readable in `ChainConfig.chains` and continue taking precedence when `ChainScope::specificity` selects them.
6. **Record notice & audit event:** Set `routing.migrated = true`, store a `RoutingMigrationNotice` if any role had empty/unmapped entries or per-role account order differences that were unified into company order, recompute derived global chains, save atomically, and emit `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED`.

---

## 8. IPC & Events

### 8.1 JSON-RPC Methods (`crates/tammad/src/ipc/providers.rs`)

- **`provider.routing.get`** (new): Returns `revision`, `role_models`, `company_accounts`, `third_party_order`, per-role `resolved` preview (`model_accounts`, `warnings`), `available_models` (canonical models with serving account lists and cost info), and `migration_notice`.
- **`provider.routing.set`** (new, CAS on `expected_revision`): Updates any subset of `role_models`, `company_accounts`, `third_party_order`, and per-role `rules` (`allow`/`deny`), recomputes derived chains atomically, persists, and emits events.
- **`provider.routing.migration.dismiss`** (new): Clears `migration_notice`.
- **`provider.accounts.models.refresh_all`** (new): Triggers immediate catalog discovery across all enabled accounts.
- **Backward compatibility:** Existing `provider.roles.get` continues returning the derived flat chains + role metadata for any older CLI/mobile reader. Existing `provider.account.models.refresh` stays unchanged and enriches its response with `catalog_source`, `discovery_error`, and `canonical_models`.

### 8.2 DCB Events (`crates/tamma-providers/src/events.rs`)

All event payloads contain only IDs, canonical slugs, counts, and Tamma error codes — never secrets, emails, or machine paths.

| Event Type | Trigger | Key Payload Fields |
|---|---|---|
| `PROVIDER.ACCOUNT.MODELS_REFRESHED` (enriched) | Any discovery attempt finishes | `provider_instance_id`, `accountId`, `status`, `modelCount`, `canonicalModelCount`, `catalogSource`, `discoveryError`, `discoveryFailureKind`, `changed`, `configGeneration` |
| `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED` (new) | Discovery fails or returns empty | `provider_instance_id`, `accountId`, `failureKind`, `reason`, `retainedCachedCount`, `consecutiveFailures`, `attemptAtMs` |
| `PROVIDER_FAILOVER.MODEL_ROUTING.UPDATED` (new) | User or auto-update changes any of the 3 lists | `revision`, `source` (`user` \| `auto_add` \| `catalog_refresh` \| `account_removed`), `changedSections`, `warningCount` |
| `PROVIDER_FAILOVER.MODEL_ROUTING.MIGRATED` (new) | One-time migration from legacy chains | `revision`, `migratedRoles`, `companyGroups`, `thirdPartyCount`, `adjustedRoles` |
| `PROVIDER_FAILOVER.CHAIN.UPDATED` (existing) | Derived `ProviderChain`s updated | Existing payload shape unchanged |

---

## 9. Desktop UI Architecture (`apps/desktop`)

Follow existing Svelte 5 runes (`$state`, `$derived`, `$effect`), `daemon.call`, and `SettingsView.svelte` page patterns:

- **`RolesPanel.svelte`** (`Settings → AI accounts → Roles`):
  - Reads `provider.routing.get` instead of flat `roles_get` pairs.
  - Each role card edits an ordered list of **models only** (drag-and-drop + keyboard `ArrowUp`/`ArrowDown`/`Home`/`End`, add-model picker filtered to discovered models + custom entry, remove button, cost mark).
  - Under each model row, renders a compact read-only **account trail** (`claude → claude-msd → claude-Hamza → antigravity → opencode`) from `resolved.model_accounts`.
  - Renders an inline warning pill when a model has zero serving accounts, and a top banner if any account has a discovery failure or a pending migration notice.
- **`ProvidersSettingsPanel.svelte`** (`Settings → AI accounts → Accounts`):
  - Groups native accounts by company (`Anthropic / Claude`, `OpenAI / Codex`, `Google / Antigravity`, `Moonshot / Kimi`, `Zhipu / GLM`, `Local`) with drag-and-drop / arrow-button reordering inside each company group.
  - Adds a **Third-party providers** section listing multi-vendor and hybrid-serving providers in their user-set order with drag-and-drop / arrow-button reordering.
  - Shows per-account catalog status badge (`Live · N models`, `Built-in`, `Stale`, `Discovery failed: <reason>`) with one-click **Refresh models** and a panel-level **Refresh all models** button.
- **Reactive updates:** When `PROVIDER.ACCOUNT.MODELS_REFRESHED`, `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED`, or `PROVIDER_FAILOVER.MODEL_ROUTING.UPDATED` arrives over the daemon stream, `ui.rolesRevision` / provider store refreshes automatically unless the user has unsaved edits (matching existing `RolesPanel.svelte:123` behavior).

---

## 10. Open Design Choices for Owner Decision (Lawh)

The following choices have a recommended default documented above and should be confirmed before coding begins:

1. **Effort variants in role lists:** Optional effort preference per role model entry (recommended) vs. always provider default vs. separate rows per effort level.
2. **Hybrid providers (e.g., Antigravity serving Opus):** Show in both Google native group and Third-party order (recommended) vs. implicit hybrid priority ahead of third-party vs. explicit opt-in toggle.
3. **Auto-update behavior on newly discovered models:** Append new non-weak matching models to roles with offer tracking (recommended) vs. auto-update only uncustomized roles vs. never auto-append after initial pre-fill.
4. **Claude Code discovery:** Built-in list + passive learning from reported turn models (recommended) vs. local config/help inspection vs. manual model entry only.
5. **Scheduled refresh cadence & failure retention:** 6h TTL + 5m/15m/60m failure backoff + retain stale catalog (recommended) vs. 24h TTL without short backoff vs. clear catalog on failure.
6. **Settings UI layout:** Keep existing Roles + Accounts pages (recommended) vs. three separate tabs vs. one unified Model Routing page.
7. **Legacy chain migration:** Automatic one-time migration on startup with dismissible notice (recommended) vs. silent migration vs. opt-in upgrade button.
8. **Built-in / failed catalogs in routing:** Allow explicit built-in (Claude) and stale-cached live catalogs in routing with badges (recommended) vs. strict fail-closed on failed discovery vs. silent `known_models` fallback.
