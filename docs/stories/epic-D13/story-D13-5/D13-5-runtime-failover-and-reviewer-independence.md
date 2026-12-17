# Story D13-5: Runtime Model-First Failover, Context Checks & Canonical Reviewer Independence

**Status:** drafted  
**Priority:** P0  
**PR:** PR B — Routing  
**Architecture:** [MODEL-ROUTING.md §5.2–5.4](../../../architecture/MODEL-ROUTING.md#52-runtime-failover-update-cratestamma-providerssrchubrs30193064)

## User Story

As a **user whose preferred model is served by both native accounts and third-party providers**,  
I want runtime failover to exhaust every account for my preferred model before dropping to the next model, keep context-window checks active on derived pairs, and judge reviewer independence by canonical model,  
So that Antigravity's Neon never jumps ahead of OpenCode's Opus, and Antigravity's Opus never passes as an independent reviewer of Claude's Opus.

## Scope

- **Model-first failover in `ProviderHub` (`crates/tamma-providers/src/hub.rs:3019–3064`):**
  - Update `HubState::preferred()` so chains derived from `ModelRoutingConfig` evaluate canonical-model slices in role order.
  - Keep same-company subscription grouping **within each canonical-model slice** (so a near-threshold native Claude account still defers to a sibling native Claude account under threshold before falling to third-party), and **never** pull a later model from a hybrid provider (e.g., Antigravity Neon) ahead of a remaining account for an earlier model (e.g., OpenCode Opus).
  - Verify per-model quota windows (`u.blocks(Some(&e.model))` / `u.group_out(Some(&e.model), now)`) advance from `(antigravity, claude-opus-5-5-high)` to `(opencode, opencode/claude-opus-5-5)` when Antigravity is out of Opus quota while Neon still has room.
- **Context-window checks & standing (`crates/tamma-providers/src/hub.rs:1439, 3310`, `roles.rs:656`):**
  - Populate `StateOracle.chosen` only from explicit per-turn picks/pins (`manual` at `hub.rs:3317`) for derived chains — never from auto-derived `(account, model)` pairs — so `context_needed` still protects against undersized context windows.
  - Ensure `roles::standing` marks auto-prefilled entries as non-named so weak-model guards stay enforced.
- **Canonical reviewer independence (`crates/tamma-providers/src/roles.rs:606–619, 801–841`):**
  - Update `roles::class_of` / `classify` to compare `CanonicalModelId::vendor` and `CanonicalModelId::slug` rather than `account.driver.vendor()`.
  - Update `roles::reviewer_order` so model-routing chains do **not** synthesize unranked models from `account.models`.

## Acceptance Criteria

1. **D13-5.AC1 · Real hub failover exhausts all accounts for model #1 before model #2.** Given Orchestrator `Opus 5.5 → Gemini 4 Neon`, Claude (`claude`, `claude-msd`), Antigravity (Opus + Neon), OpenCode (Opus + Neon):
   - `claude` quota-out → selects `claude-msd` (Opus).
   - `claude-msd` quota-out → selects `antigravity` (Opus).
   - `antigravity` **per-model Opus quota-out** (with Neon still available on Antigravity) → selects `opencode` (Opus), **not** `antigravity` (Neon).
   - `antigravity` over threshold on Opus (with Neon under threshold on Antigravity) → selects `opencode` (Opus), **not** `antigravity` (Neon).
   - `opencode` Opus quota-out → selects `antigravity` (Neon), then `opencode` (Neon).
2. **D13-5.AC2 · Same-company native preference preserved inside each model slice.** When `claude` is past threshold (95%) and sibling `claude-msd` is at 25%, `claude-msd` is picked before `antigravity` or `opencode`.
3. **D13-5.AC3 · Context-window checks still run on derived entries.** A large prompt exceeding a derived entry's `context_tokens` skips that entry with `Exclusion::ContextTooSmall` instead of bypassing the check via `StateOracle.chosen`.
4. **D13-5.AC4 · Canonical reviewer independence.** A review of work authored on `claude` (`claude-opus-5-5`) running on `antigravity` (`claude-opus-5-5-high`) or `opencode` (`opencode/claude-opus-5-5`) records `FreshSession` (not `CrossProvider`). A review on `claude-fable-5-2` via any provider records `CrossModel`. A review on `gpt-6.2-astra` or `gemini-4-neon` records `CrossProvider`.
5. **D13-5.AC5 · No unranked model injection.** `reviewer_order` never appends unranked models from `account.models` when routing a `ModelRoutingConfig`-derived chain.

## Tests

- Real `ProviderHub::select` and `ProviderHub::run_turn` integration tests in `crates/tamma-providers/tests/model_routing_failover.rs`:
  - Full chain failover: native #1 → native #2 → hybrid Antigravity Opus → per-model Opus quota hit on Antigravity (Neon still healthy) → OpenCode Opus → Antigravity Neon → OpenCode Neon.
  - Preemptive threshold test: Antigravity Opus over threshold does not jump to Antigravity Neon while OpenCode Opus is eligible; `claude` over threshold defers to sibling `claude-msd`.
  - Context-window check test: derived third-party entry with small `config.context_tokens` is excluded with `ContextTooSmall`.
  - Reviewer independence tests: Claude Opus authored + Antigravity Opus reviewer → `FreshSession`; Claude Opus authored + Antigravity Neon reviewer → `CrossProvider`; verify no unranked model synthesized into Reviewer chain.
