# Story D13-2: Reliable Per-Driver Model Discovery & Fixtures

**Status:** drafted  
**Priority:** P0  
**PR:** PR A — Discovery  
**Architecture:** [MODEL-ROUTING.md §3.1–3.2](../../../architecture/MODEL-ROUTING.md#3-model-discovery-audit--target-design-p0)

## User Story

As a **user configuring AI providers**,  
I want every driver to discover its available models reliably and report any failure loudly,  
So that Tamma never shows a silent empty list or drops models I actually have access to.

## Scope

Audit and harden `discover_models` across every driver and `ProviderHub`:

- **Claude (`drivers/claude.rs`):** Keep built-in `MODEL_ALIASES` explicitly tagged `catalog_source = "builtin"`. Learn newly reported `actualModel` IDs from completed turns (`PROVIDER_RUN.FINISH.SUCCEEDED`) after `safe_model_metadata` validation.
- **Codex (`drivers/codex.rs`):** Return an explicit error if paged `model/list` returns malformed JSON or zero valid models; verify auth/transport error classification.
- **Antigravity (`drivers/acp.rs`):** Harden `agy models` tab-separated parsing and fallback to ACP `initialize` / `session/new` (`configOptions` + `availableModels`). Record a clear failure if both fail instead of returning empty.
- **OpenCode (`drivers/extra_harnesses.rs`):** Parse `opencode models` strictly; return a parse/empty error on unexpected stdout or zero `provider/model` entries; distinguish auth errors vs unavailable binary.
- **ACP Registry (`drivers/acp.rs` — Kimi Code, GLM Agent):** Verify `initialize` `_meta.models` and `session/new` `configOptions`/`availableModels` + `settled_models` grace wait; return explicit errors on empty or malformed payloads.
- **HTTP APIs (`drivers/http_api.rs` — OpenRouter, Anthropic API, OpenAI API, Ollama, LM Studio):** Return a parse error when HTTP 200 omits the expected `data`/`models` array instead of silently returning `vec![]`.
- **Large catalog cap (`hub.rs` `sanitize_catalog`):** Prioritize role-referenced, custom/default, and shipped-table models before applying the `MAX_CATALOG_MODELS = 500` cap so OpenRouter never silently drops frontier models.
- **Catalog metadata (`registry.rs`, `hub.rs`):** Add `catalog_source` (`live | builtin | cached_stale | failed`), `last_discovery_attempt_ms`, `discovery_failure_kind`, and `consecutive_discovery_failures`. Retain `last_good_models` marked `cached_stale` on transient refresh failure.

## Acceptance Criteria

1. **D13-2.AC1 · No silent empty lists.** Every driver returns `Err(ProviderError)` on zero valid models, malformed output, auth failure, or missing binary. `ProviderHub` always sets `discovery_error` and `discovery_failure_kind` when discovery fails.
2. **D13-2.AC2 · Stale retention on transient failure.** If an account had a live catalog and a later refresh fails, `models` is retained, `catalog_source` becomes `"cached_stale"`, and `discovery_error` records the plain-English reason.
3. **D13-2.AC3 · OpenRouter frontier models survive the cap.** Given a 700-model OpenRouter `/v1/models` response where `anthropic/claude-opus-5-5` and `google/gemini-4-neon` appear after index 500, both are preserved in the sanitized catalog.
4. **D13-2.AC4 · Claude passive model learning.** When a Claude Code turn reports a new valid model ID in `actualModel`, it is added to the account's catalog without running any probe turn.
5. **D13-2.AC5 · Secret & path safety.** Raw stderr, tokens, emails, and machine paths never appear in `discovery_error` or logs.

## Tests

- Fixture-driven tests per driver (under `crates/tamma-providers/tests/discovery_fixtures.rs` and driver unit modules):
  - **Claude:** built-in list tagged `builtin`; passive learning from completed turn; unsafe/path-like `actualModel` rejected.
  - **Codex:** multi-page `model/list` fixture, empty list error, malformed JSON error, auth expired error.
  - **Antigravity:** `agy models` fixture (including `claude-opus-5-5-high`, `gemini-4-neon-high`), ACP `initialize`/`session/new` fixture, both-fail error.
  - **OpenCode:** `opencode models` fixture (`opencode/claude-opus-5-5`, `anthropic/claude-sonnet-5-5`), header-only/empty stdout error, non-zero exit error.
  - **ACP Kimi & GLM:** `kimi-code` and `glm-acp-agent` `session/new` `configOptions` + `config_option_update` fixtures, empty session error.
  - **OpenRouter / HTTP APIs / Ollama:** `/v1/models` and `/api/tags` fixtures, missing `data` key parse error, 700-model OpenRouter prioritization test.
  - **Pi / Cursor / Gemini:** `pi --list-models` fixture; `cursor`/`gemini` explicit `unsupported` status.
- Hub test verifying `cached_stale` retention when a second refresh fails after an initial live refresh.
