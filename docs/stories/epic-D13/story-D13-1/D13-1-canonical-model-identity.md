# Story D13-1: Canonical Model Identity & Normalization Table

**Status:** drafted  
**Priority:** P0  
**PR:** PR A — Discovery  
**Architecture:** [MODEL-ROUTING.md §2](../../../architecture/MODEL-ROUTING.md#2-canonical-model-identity-and-mapping-table)

## User Story

As a **user with multiple providers**,  
I want Tamma to recognize that `claude-opus-5-5`, `opus`, `claude-opus-5-5-high`, `opencode/claude-opus-5-5`, and `anthropic/claude-opus-5-5` are all the same model — without merging distinct models or confusing local models with hosted ones,  
So that routing groups every account offering that model accurately.

## Scope

- New pure module `crates/tamma-providers/src/canonical_model.rs`:
  - `CanonicalModelId { vendor, family, version, slug }`
  - `ModelVariant { effort, context_tag, release_date }`
  - `ParsedModel { canonical, variant, provider_id }`
  - `parse_model(raw_id: &str, account: &ProviderInstance, pricing: &Pricing) -> ParsedModel`
  - `select_provider_variant(candidates: &[ParsedModel]) -> Option<&ParsedModel>`
- Exact-ID / alias match FIRST against `pricing/prices.json` and `pricing/aliases.json` before stripping dates or effort suffixes.
- Pass `&ProviderInstance` so `suggestions::local_endpoint(account)` detects both local runtimes (`Ollama`, `LmStudio`) and loopback/private `config.base_url` API endpoints.
- Consistently namespace local slugs (`local:<base>`) and unknown hosted slugs (`<vendor>:<base>`).

## Acceptance Criteria

1. **D13-1.AC1 · Cross-driver equivalence.** Claude (`claude-opus-5-5`, `opus`, `claude-opus-5-5[1m]`), Anthropic API (`claude-opus-5-5-20260801`), Antigravity (`claude-opus-5-5-high`, `claude-opus-5-5-medium`), OpenCode (`opencode/claude-opus-5-5`, `anthropic/claude-opus-5-5`), and OpenRouter (`anthropic/claude-opus-5-5`) all parse to `vendor = "anthropic"`, `family = "claude-opus"`, `version = Some("5.5")`, `slug = "claude-opus-5-5"`.
2. **D13-1.AC2 · Exact-ID match prevents false merges.** `gpt-5.1-codex` and `gpt-5.1-codex-max` (`prices.json:71–72`), `codex-mini-latest`, and `kimi-k3.1-pro-highspeed` stay distinct canonical models because exact table lookup runs before suffix stripping.
3. **D13-1.AC3 · Effort and date separation.** Effort suffixes (`-minimal`, `-low`, `-medium`, `-high`, `-xhigh`, and `-max` only when exact lookup misses and the stem matches a known model), context tags (`[1m]`), and release dates (`-YYYYMMDD`, `-YYYY-MM-DD`, `-latest`) are separated into `ModelVariant` while preserving `provider_id` verbatim.
4. **D13-1.AC4 · Deterministic variant selection.** When an account lists multiple wire IDs for one canonical model, `select_provider_variant` prefers the exact non-dated full ID over an alias, else deterministic effort preference (`medium → high → low → xhigh → minimal`), else newest dated snapshot.
5. **D13-1.AC5 · Local and unknown namespacing.** Local models (Ollama, LM Studio, or an OpenAI-compatible account with `config.base_url = "http://127.0.0.1:8000"`) always get `vendor = "local"` and `slug = "local:<base>"` (never matching hosted models). Unknown hosted models get `slug = "<vendor>:<base>"`.

## Tests

- Unit tests in `crates/tamma-providers/src/canonical_model.rs` covering every row of the mapping table in `MODEL-ROUTING.md §2.3`.
- Non-collision test: `gpt-5.1-codex` ≠ `gpt-5.1-codex-max`, and unknown `foo-max` ≠ `foo`.
- Local isolation tests: Ollama `claude-opus-5-5` → `local:claude-opus-5-5`; `OpenAiApi` with loopback `base_url` `http://127.0.0.1:8000` + `claude-opus-5-5` → `local:claude-opus-5-5`.
- Deterministic variant selection tests across aliases, effort suffixes, and dated snapshots.
