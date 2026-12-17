# Story D13-1: Canonical Model Identity & Normalization Table

**Status:** drafted  
**Priority:** P0  
**PR:** PR A — Discovery  
**Architecture:** [MODEL-ROUTING.md §2](../../../architecture/MODEL-ROUTING.md#2-canonical-model-identity-and-mapping-table)

## User Story

As a **user with multiple providers**,  
I want Tamma to recognize that `claude-opus-5-5`, `opus`, `claude-opus-5-5-high`, `opencode/claude-opus-5-5`, and `anthropic/claude-opus-5-5` are all the same model,  
So that routing groups every account offering that model together cleanly.

## Scope

- New pure module `crates/tamma-providers/src/canonical_model.rs`:
  - `CanonicalModelId { vendor, family, version, slug }`
  - `ModelVariant { effort, context_tag, mode_tag, release_date }`
  - `ParsedModel { canonical, variant, provider_id }`
  - `parse_model(raw_id, driver, pricing) -> ParsedModel`
  - `select_provider_variant(candidates, preferred_effort) -> Option<&ParsedModel>`
- Reuse shipped `pricing/prices.json` and `pricing/aliases.json` so pricing, context checks, reviewer independence, and routing share one canonical model identity.
- Keep local models (`Ollama`, `LmStudio`, loopback API) scoped to `vendor = "local"` so they never collide with hosted frontier models.

## Acceptance Criteria

1. **D13-1.AC1 · Cross-driver equivalence.** Claude (`claude-opus-5-5`, `opus`, `claude-opus-5-5[1m]`), Anthropic API (`claude-opus-5-5-20260801`), Antigravity (`claude-opus-5-5-high`, `claude-opus-5-5-medium`), OpenCode (`opencode/claude-opus-5-5`, `anthropic/claude-opus-5-5`), and OpenRouter (`anthropic/claude-opus-5-5`) all parse to `vendor = "anthropic"`, `family = "claude-opus"`, `version = Some("5.5")`, `slug = "claude-opus-5-5"`.
2. **D13-1.AC2 · Effort and variant separation.** Effort suffixes (`-minimal`, `-low`, `-medium`, `-high`, `-xhigh`, `-max`), context tags (`[1m]`), and release dates (`-YYYYMMDD`, `-YYYY-MM-DD`, `-latest`) are separated into `ModelVariant` while preserving the original `provider_id` verbatim.
3. **D13-1.AC3 · Multi-vendor coverage.** Codex (`gpt-6.2-astra`, `gpt-6.2-sol`), Antigravity/Gemini (`gemini-4-neon-high`, `gemini-4-carbon-medium`), Kimi (`kimi-code/k3.1-pro`, `k3.1-pro`), and GLM (`glm-4.7`, `zhipu/glm-4.7`) parse to their expected `(vendor, family, version, slug)`.
4. **D13-1.AC4 · Deterministic variant selection.** When an account offers multiple wire IDs for one canonical model, `select_provider_variant` picks the matching requested effort first, else the canonical bare/full ID over an alias, else a deterministic default effort order (`medium → high → low → xhigh → minimal`).
5. **D13-1.AC5 · Local & unknown safety.** Local models (`qwen2.5:7b`, or a local `claude-opus-5-5` on Ollama) always get `vendor = "local"` and never match hosted Anthropic/OpenAI/Google canonical models. Unknown hosted models get a deterministic fallback without panicking or colliding.

## Tests

- Unit tests in `crates/tamma-providers/src/canonical_model.rs` covering every row of the mapping table in `MODEL-ROUTING.md §2.4`.
- Variant selection tests: requested effort match, fallback when effort missing, bare full ID preferred over short alias, newest dated snapshot preferred when only dated IDs exist.
- Local isolation tests: Ollama `claude-opus-5-5` does not match Anthropic `claude-opus-5-5`.
- Integration test verifying `roles::same_model` uses canonical equivalence so Antigravity `claude-opus-5-5-high` and Claude `opus` are recognized as the same model during reviewer-independence checks.
