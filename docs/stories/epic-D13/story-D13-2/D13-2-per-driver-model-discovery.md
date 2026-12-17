# Story D13-2: Reliable Per-Driver Model Discovery & Fixtures

**Status:** drafted  
**Priority:** P0  
**PR:** PR A — Discovery  
**Architecture:** [MODEL-ROUTING.md §3.1–3.3](../../../architecture/MODEL-ROUTING.md#3-model-discovery-audit--target-design-p0)

## User Story

As a **user configuring AI providers**,  
I want every driver to discover its verified models reliably and report any failure loudly — without mixing built-in guesses, custom entries, or unauthenticated accounts into verified catalogs,  
So that routing reflects what each account truly offers.

## Scope

- **Separate verified vs suggested/custom catalogs (`registry.rs`, `hub.rs:10752–10813`):**
  - Add `CatalogSource` (`Live`, `Builtin`, `CachedStale`, `Failed`, `Unsupported`), `verified_models: Vec<String>`, `last_discovery_attempt_ms`, `discovery_failure_kind`, and `consecutive_discovery_failures` to `ProviderInstance`.
  - Keep `custom_models` and `default_model` strictly separate from `verified_models`.
  - Clear `verified_models` on sign-out or credential replacement.
  - Retain same-credential-generation `verified_models` as `CachedStale` on transient refresh failure alongside `discovery_error`.
- **Harden `discover_models` per driver:**
  - `ClaudeAgent` (`drivers/claude.rs:1651`): explicit `CatalogSource::Builtin` with shipped Claude list (never reported as a fake live failure).
  - `Codex` (`drivers/codex.rs:2297`): return explicit error on empty list, malformed JSON, auth expired, or unavailable binary.
  - `Antigravity` (`drivers/acp.rs:1796`): harden `agy models` parsing and ACP `initialize`/`session/new` fallback; preserve specific error if both fail.
  - `OpenCode` (`drivers/extra_harnesses.rs:1619`): strict `opencode models` parser; error on empty/header-only stdout, auth errors, or non-zero exit.
  - `AcpRegistry` (`kimi-code`, `glm-acp-agent`, etc. — `drivers/acp.rs:1796`, `probers.rs:450`): explicit errors on empty or malformed session catalogs.
  - `HttpApi` (`openrouter`, `anthropicApi`, `openaiApi`, `ollama`, `lmstudio` — `drivers/http_api.rs:2207`): return parse error when HTTP 200 omits `data`/`models` array; return empty error when array is empty.
  - `Pi` (`drivers/extra_harnesses.rs:1619`): add fixture tests for `pi --list-models`.
  - `Cursor` & `Gemini` (`drivers/extra_harnesses.rs:1623`): record explicit `CatalogSource::Unsupported` with clear reason (never a silent empty `Live` catalog).
- **Prioritize large catalogs before capping (`hub.rs:10178` `MAX_CATALOG_MODELS = 500`):** keep models referenced by existing `ChainConfig.chains`, `default_model`, `custom_models`, and shipped `pricing/prices.json` / `roles/suggestions.json` before applying the 500-entry cap (zero dependency on PR B).

## Acceptance Criteria

1. **D13-2.AC1 · Verified vs suggested separation.** Failed discovery never populates `verified_models` with `known_models` guesses. `custom_models` and `default_model` never mutate `verified_models`. Sign-out or credential rotation clears prior-generation `verified_models`.
2. **D13-2.AC2 · Explicit testable outcomes across all drivers.** Live-discovery drivers (Codex, Antigravity, OpenCode, ACP Kimi/GLM, OpenRouter, Anthropic/OpenAI API, Pi, Ollama, LM Studio) have fixture tests for valid, empty, auth-error, and malformed responses. Built-in (Claude) and explicitly unsupported drivers (Cursor, Gemini) have fixture tests confirming `Builtin` / `Unsupported` outcomes (never silent empty `Live` lists).
3. **D13-2.AC3 · Stale retention on transient failure.** If an account had `Live` `verified_models` and a later refresh fails transiently, `verified_models` is kept, `catalog_source` becomes `CachedStale`, and `discovery_error` is recorded.
4. **D13-2.AC4 · OpenRouter frontier models survive the 500-model cap.** Given a 700-model OpenRouter response where `anthropic/claude-opus-5-5` and `google/gemini-4-neon` appear after index 500, both are preserved.
5. **D13-2.AC5 · Secret & path safety.** Raw stderr, tokens, emails, and machine paths never appear in `discovery_error` or logs.

## Tests

- Fixture-driven tests in `crates/tamma-providers/tests/discovery_fixtures.rs` covering every driver:
  - Live-discovery fixtures: Codex (multi-page / empty / malformed / auth), Antigravity (`agy models` Opus+Neon + ACP `session/new` + failure), OpenCode (valid / header-only / empty / exit-1 / auth), ACP Kimi & GLM (`session/new` + `config_option_update` + empty / auth / malformed), OpenRouter / Anthropic API / OpenAI API / Ollama / LM Studio (valid / missing key / empty / 401 / 700-model cap), Pi (valid / empty / malformed).
  - Non-live fixtures: Claude (`Builtin`), Cursor & Gemini (`Unsupported` recorded loudly).
- Hub tests verifying `verified_models` separation, credential rotation invalidation, and `CachedStale` retention.
