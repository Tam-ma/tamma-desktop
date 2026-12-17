# Story D13-6: Runtime Model-First Failover, Context Checks, Model Sizing & Canonical Reviewer Independence

**Status:** drafted  
**Priority:** P0  
**PR:** PR B — Routing  
**Architecture:** [MODEL-ROUTING.md §5.3–5.6](../../../architecture/MODEL-ROUTING.md#53-runtime-model-first-failover-hubrs30193064-34443458-35103524-hubmodel_sizers187198)

## User Story

As a **user whose preferred model is served by both native accounts and third-party providers**,  
I want real `ProviderHub` failover to try every remaining account (and recovered sibling) for my preferred model before dropping to the next model, respect role order under model sizing, keep context-window checks active on derived entries, and judge reviewer independence by canonical model,  
So that routing matches my lists under real quota exhaustion, thresholds, recovery, sizing, and reviews.

## Scope

Depends on `D13-5` (`ProviderHub` wired to `ModelRoutingConfig`, with `canonical_model` and `effort` carried directly on each `ChainEntry`).

- **Entry-attached metadata through reordering & pins (`hub.rs:3130`, `hub.rs:3255`):**
  - Read `canonical_model` and `effort` directly from each `ChainEntry` (deriving `canonical_model` for pinned/legacy entries inserted at `hub.rs:3255`), so `fallback_order`, `reviewer_order`, and pin insertion never misalign model or effort metadata.
- **Model-first failover in `ProviderHub` (`crates/tamma-providers/src/hub.rs:3019–3064`):**
  - Update `HubState::preferred()` so derived chains evaluate canonical-model slices in role order, keeping same-company subscription grouping **inside each canonical-model slice only**.
- **`ContextTooSmall` sibling suppression scoping (`crates/tamma-providers/src/hub.rs:3444–3458`):**
  - On derived chains, scope the `!plain.iter().any(...)` check in `too_small` (`hub.rs:3452–3458`) to candidates sharing the **same canonical model** as `cur.position`, so a larger-context sibling for model #1 (`claude-2` Opus) is not suppressed by model #2 (`claude-1` Sonnet) on the current account. Update `tests/weak_model_fallback.rs:819` (`issue_589_a_fitting_model_on_the_running_account_keeps_its_sibling_aside`) for legacy/scoped chains and add a derived-chain regression test.
- **Recovered-sibling `advance` scoping (`crates/tamma-providers/src/hub.rs:3510–3524`):**
  - Restrict `sibling(d)` and `advance` in `hub.rs:3506–3524` to candidates sharing the **same canonical model** as `cur.position`, so a later sibling offering model #2 never excludes a recovered sibling offering model #1.
- **Model sizing interaction (`crates/tamma-providers/src/hub/model_size.rs:187–198`):**
  - Update `Hint::apply` so Jev P3 model sizing respects canonical model identity and role model-order precedence (following the owner's Lawh decision: recommended default allows switching only to a model also ranked in the role's model list on the same account, never to an unranked model).
- **Context-window checks & standing (`crates/tamma-providers/src/hub.rs:1439, 3310`, `roles.rs:656`):**
  - Keep `StateOracle.chosen` limited to explicit per-turn picks/pins (`manual` at `hub.rs:3317`) on derived chains so `context_needed` still checks derived entries.
  - Mark auto-prefilled derived entries non-named in `roles::standing` so weak-model guards stay active.
- **Canonical reviewer independence (`crates/tamma-providers/src/roles.rs:606–619, 801–841`):**
  - Update `roles::class_of` / `classify` to compare `CanonicalModelId::vendor` and `CanonicalModelId::slug` rather than `account.driver.vendor()`.
  - Update `roles::reviewer_order` so model-routing chains never synthesize unranked models from `account.models`.
- **Per-attempt effort resolution, verified provider mapping & fallback (`hub.rs`, `driver.rs`, `drivers/extra_harnesses.rs`):**
  - Resolve effective effort (`TurnSpec.options.reasoning_effort` > `entry.effort` > `default_role_turn_options` at `hub.rs:970` > provider default) **per attempt BEFORE `chains::evaluate` AND BEFORE `check_turn_options` (`hub.rs:8776`)**:
    - For Antigravity (and any wire-ID-encoded effort provider), re-select `entry.model` via `select_provider_variant(candidates, effective_effort)` BEFORE `chains::evaluate` so eligibility, availability, context window, and per-model quota checks evaluate the exact wire ID (`claude-opus-5-5-low` vs `-high`) that will run.
    - For flag-based providers, map effective effort against **verified per-model support** in `driver::model_options` (Claude `stream_json`: `low..max`; Codex: `minimal..high` / `low..high`; OpenAI API: `low..high` ONLY per `http_api.rs:2097`; OpenCode: `extra_harnesses.rs:1485, 1508` are the insertion points where `--variant=<level>` / ServeBridge `"variant"` will be emitted **only** when per-model variant support is verified — nothing emits it today, and unverified models omit `--variant`) **before** `check_turn_options` (`hub.rs:8776`) so unsupported options never trigger `HubError::invalid`.
  - Apply the exact fallback rule: **highest supported level at or below the requested effort**; if none exists, pick the **lowest supported level** and log it; if the provider/model has no verified effort support, omit the option cleanly without failing the turn. Record `requestedEffort` and `resolvedEffort` in `PROVIDER_RUN.ROLE.RESOLVED`.

## Acceptance Criteria

1. **D13-6.AC1 · Model-first failover & per-model quotas (`hub.rs:3019–3064`).** Given Orchestrator `Opus 5.5 → Gemini 4 Neon`, Claude (`claude`, `claude-msd`), Antigravity (Opus + Neon), OpenCode (Opus + Neon):
   - `claude` quota-out → `claude-msd` (Opus) → `antigravity` (Opus).
   - `antigravity` **per-model Opus quota-out** (with Neon still available on Antigravity) → `opencode` (Opus), **not** `antigravity` (Neon).
   - `antigravity` over threshold on Opus (with Neon under threshold on Antigravity) → `opencode` (Opus), **not** `antigravity` (Neon).
   - `opencode` Opus quota-out → `antigravity` (Neon) → `opencode` (Neon).
   - `claude` past threshold (95%) with `claude-msd` at 25% → `claude-msd` before `antigravity`/`opencode`.
2. **D13-6.AC2 · `ContextTooSmall` and recovered-sibling `advance` scoped to same model (`hub.rs:3444–3458, 3510–3524`).**
   - When `claude-1` (Opus) fails `ContextTooSmall` and `claude-2` (Opus) has a larger context window while `claude-1` (Sonnet, model #2) also fits, failover selects `claude-2` (Opus) — not `claude-1` (Sonnet).
   - When `claude-2` (Opus) hits quota, `claude-1` (Opus) has recovered at an earlier position, and `claude-3` appears later offering model #2 (Sonnet), failover selects recovered `claude-1` (Opus) — not `claude-3` (Sonnet) or third-party.
3. **D13-6.AC3 · Model sizing obeys role precedence (`hub/model_size.rs:187–198`).** With Jev P3 in `DecisionMode::Act`, `Hint::apply` cannot replace the selected model with a model absent from the role's model list (and follows the confirmed Lawh precedence rule).
4. **D13-6.AC4 · Context-window checks enforced on derived entries (`hub.rs:1439, 3310`).** A large prompt exceeding a derived third-party entry's `context_tokens` excludes that entry with `Exclusion::ContextTooSmall` instead of bypassing the check.
5. **D13-6.AC5 · Canonical reviewer independence (`roles.rs:606–619, 801–841`).** Work authored on `claude` (`claude-opus-5-5`) reviewed on `antigravity` (`claude-opus-5-5-high`) or `opencode` (`opencode/claude-opus-5-5`) records `FreshSession` (never `CrossProvider`); `claude-fable-5-2` records `CrossModel`; `gemini-4-neon` or `gpt-6.2-astra` records `CrossProvider`. `reviewer_order` never injects unranked models.
6. **D13-6.AC6 · Entry-attached metadata, per-attempt effort resolution & verified fallback.** Reordering (`reviewer_order`, `fallback_order`) and pin insertion (`hub.rs:3255`) preserve each entry's own `canonical_model` and `effort`. Effective effort resolves per attempt **before** `chains::evaluate` and `check_turn_options` (`hub.rs:8776`):
   - An explicit per-turn `Low` override on a `High` role re-selects Antigravity `claude-opus-5-5-low` before eligibility/quota checks and applies `Low` if it falls back to another provider (e.g., Claude `--effort=low` or Codex `model_reasoning_effort="low"`).
   - Verified per-model capabilities only: OpenAI API uses `low`/`medium`/`high` (stepping `minimal` → `low` logged); OpenCode omits `--variant` unless per-model variant support is verified (emitting `--variant` / bridge `"variant"` when verified); Codex steps `max` → `high`; Claude steps `minimal` → `low` (logged); unsupported drivers omit effort cleanly without failing `hub.rs:8776`.

## Tests

- End-to-end `ProviderHub::select` and `ProviderHub::run_turn` tests in `crates/tamma-providers/tests/model_routing_failover.rs` (running against the real wired hub from D13-5):
  - Full failover sequence including per-model Opus quota exhaustion on Antigravity while Neon remains available, and Antigravity Opus over-threshold while Neon is under threshold.
  - `ContextTooSmall` sibling regression test (`hub.rs:3444–3458`): larger-context `claude-2` (Opus) beats `claude-1` (Sonnet) on a derived chain when `claude-1` (Opus) is too small; existing `tests/weak_model_fallback.rs:819` updated accordingly.
  - Recovered-sibling test (`hub.rs:3510–3524`): `claude-1` (Opus, recovered) is selected when `claude-2` (Opus) exhausts even though `claude-3` offers model #2 (Sonnet) later in the chain.
  - Model-sizing test (`hub/model_size.rs:187–198`): Jev P3 `Act` mode respects role model-order precedence and never swaps to an unranked model.
  - Context-window test: derived entry with small `config.context_tokens` is excluded with `ContextTooSmall`.
  - Reviewer independence tests: Claude Opus authored + Antigravity Opus reviewer → `FreshSession`; Claude Opus authored + Antigravity Neon reviewer → `CrossProvider`; no unranked model injected.
  - Entry-attached metadata tests: reviewer reordering (`hub.rs:3130`) and pin insertion (`hub.rs:3255`) keep each entry's own `effort` and `canonical_model` (a reordered reviewer never inherits another model's effort).
  - Per-attempt effort dispatch & fallback tests (before `chains::evaluate` and `hub.rs:8776`):
    - Explicit per-turn `Low` override on a `High` role selects Antigravity `claude-opus-5-5-low` (checking per-model quota on `-low`, not `-high`), and when Antigravity fails over to Claude/Codex, dispatches `low` on the fallback provider;
    - Claude (`stream_json`) receives `--effort=high` and steps `minimal` → `low` (logged);
    - Codex receives `model_reasoning_effort="high"` and steps `max` → `high`;
    - OpenAI API receives `low`/`medium`/`high` (steps `minimal` → `low` logged; never sends `minimal`);
    - OpenCode omits `--variant` when per-model variant support is unverified, and sends `--variant=high` / bridge `"variant": "high"` when verified;
    - Unsupported driver (Ollama / ACP / Claude `agent_sdk`) omits effort cleanly without triggering `hub.rs:8776` `HubError::invalid`.
