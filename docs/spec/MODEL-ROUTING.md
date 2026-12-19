# Model Routing — Product Specification

**Status:** Confirmed (owner Lawh decisions recorded)  
**Owner:** Epic D13  
**Related:** [Architecture & design](../architecture/MODEL-ROUTING.md) · [Multi-account providers & failover](../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md) · [Epic D13 plan](../stories/epic-D13/README.md)

## 1. Goal

Replace flat per-role `(account, model)` lists with three short lists the user manages directly. Tamma discovers which models each added provider really offers and builds each role's account fallback order automatically.

Available-model discovery is **P0**. Every list, pre-fill, and fallback depends on it.

## 2. What the User Sees and Can Do

### 2.1 List 1 — Role Model Order (Settings → AI accounts → Roles)

Each work role (`Chat / Orchestrator`, `Developer`, `Tester`, `Architect`, `Reviewer`, `Writer`, `UX Designer`, `Lead`) has an ordered list of **models only**.

- No accounts appear in the editable role list (for example: `Opus 5.5` → `Gemini 4 Neon` → `GPT 6.2 Sol`).
- Each model row can optionally set a **reasoning effort level** (for example: `Opus 5.5 · High`, `Gemini 4 Neon · Medium`, or `Default`). Each provider applies it natively when supported, or falls back to the **highest supported level at or below the request** (else the lowest supported level, logged; or provider default if the model has no effort control) without failing the turn.
- Users can add, remove, and reorder models with drag-and-drop or keyboard arrows (`Up` / `Down` / `Home` / `End`). Every role must keep at least one model: removing the last model or saving an empty role is blocked.
- Under each model, the app shows the read-only **computed account order** that will serve it (for example: `claude → claude-msd → claude-Hamza → antigravity → opencode`).
- Models keep their cost marks (`$` / `$$` / `$$$`). Per-role allow/deny rules stay editable.
- If no enabled account offers a model in a role, the row stays visible with a clear warning badge and is skipped at runtime.

### 2.2 List 2 — Native Company Account Order (Settings → AI accounts → Accounts)

Accounts are grouped by their native company (Claude / Anthropic, Codex / OpenAI, Antigravity & Gemini / Google, Kimi / Moonshot, GLM / Zhipu, Local).

- Each company group lists its accounts in the user's preferred order (for example, Claude: `claude` → `claude-msd` → `claude-Hamza`). By default, subscriptions come before paid API key accounts.
- Users can reorder accounts inside each company group.
- Reordering updates every model owned by that company immediately.

### 2.3 List 3 — Third-Party Provider Order (Settings → AI accounts → Accounts)

Providers that serve another company's models appear in a **Third-party providers** list ordered by **provider** (for example: `Antigravity` → `OpenCode` → `OpenRouter`, and future routers such as `Orca Router`).

- If a third-party provider has multiple accounts (for example, two OpenCode accounts), they share one provider position and keep their own account order inside that provider.
- A provider counts as **native** for its own company's models (Antigravity for Gemini 4 Neon) and **third-party** for another company's models it advertises (Antigravity for Claude Opus 5.5).

### 2.4 Computed Account Order Per Model

The app computes every model's account list automatically:

1. **Native company accounts first**, in company order (defaulting to subscriptions before paid API keys) — only enabled, active accounts that offer the model.
2. **Third-party providers next**, in third-party provider order (and each provider's internal account order) — only enabled, active accounts that offer the model, never repeating an account already listed as native.

Example:
- **Opus 5.5:** `claude` → `claude-msd` → `claude-Hamza` → `antigravity` → `opencode`
- **Gemini 4 Neon:** `antigravity` → `opencode`

At runtime, failover tries every eligible account for the first model (native accounts first, then third-party) before falling to the next model in the role.

### 2.5 Pre-Fill and Automatic Updates

- **Pre-fill:** When a user has no saved role orders yet, Tamma pre-fills each role from models verified on active, signed-in subscription accounts and active paid API key accounts (ordering paid API keys after subscriptions, using the shipped role suitability table; project-restricted accounts are excluded from global pre-fill). Unoffered, unauthenticated, and weak models are never pre-filled. The user confirms once (**Accept suggested order**) before the first run starts.
- **Provider added or signed in:** Tamma discovers the account's models, adds the account to its company/provider list, and recomputes every model's serving account list. Uncustomized roles update automatically; customized roles are never overwritten.
- **Provider removed or disabled:** Computed model chains update immediately. Newly unserved models stay in the role list with a visible warning.
- **Model catalog changes:** When a refresh adds or drops models on an account, computed chains and warnings update immediately.

### 2.6 Available-Model Discovery (P0)

- Discovery runs automatically on account add (non-blocking), after sign-in, on daemon startup for stale/empty/failed catalogs, and on a background schedule while the daemon runs.
- Users can manually refresh one account or all accounts.
- Every account shows its catalog status plainly: **Live** (with model count and last-checked time), **Built-in list** (for tools without a list command, such as Claude Code), **Stale (cached)** when a refresh fails after a prior live read, or **Discovery failed** with a plain-English reason.
- Silent empty lists are forbidden. Every driver has an explicit, testable discovery outcome:
  - **Live discovery:** Codex, Antigravity, OpenCode, ACP Registry (Kimi, GLM, etc.), OpenRouter, Anthropic API, OpenAI API, Pi, Ollama, LM Studio.
  - **Built-in list (no quiet CLI list command):** Claude Code.
  - **Explicitly unsupported (shown loudly, never silent empty):** Cursor CLI, Gemini CLI (until a quiet list command exists).

### 2.7 Warnings

1. **Unserved model in a role:** Shown inline on the model row ("No enabled account offers Opus 5.5") and skipped at runtime.
2. **Role with zero serving accounts:** Saving an empty role is blocked, so a configured role always lists at least one model. When none of a configured role's models currently has a serving account (for example, after an account is removed or disabled), the role card shows a clear warning and runs suspend with an actionable message naming the unserved models (`ROLES.UNSERVED`, preserving the role's switching policy and rules) instead of asking to set up roles from scratch.
3. **Discovery failure:** Shown on the account card and summarized as a non-blocking banner on Roles.
4. **One-time migration notice:** Shown after upgrading from flat chains, linking to Roles and Accounts.

## 3. Acceptance Criteria

1. **Discovery (P0):** Every live-discovery driver has fixture tests covering valid, empty, auth-error, and malformed output. Built-in drivers (Claude Code) and explicitly unsupported drivers (Cursor CLI, Gemini CLI) have fixture tests confirming their documented `builtin` / `unsupported` outcomes (never silent empty lists). Discovery runs on add, login, startup, and schedule, and records failures loudly.
2. **Canonical identity & effort mapping:** Different provider IDs for the same model map to one canonical model without merging distinct priced models or colliding local models with hosted models. Per-role effort levels map natively per provider when verified (Antigravity `-low`/`-medium`/`-high` IDs, Claude `--effort`, Codex `model_reasoning_effort`, OpenAI API `reasoning_effort`, and OpenCode `--variant` only when per-model variant support is verified) and fall back deterministically to the highest supported level at or below the request (else the lowest supported level, logged, or provider default) without failing the turn.
3. **Pure resolver & failover:** Derived chains place native accounts before third-party providers (ordered by provider, then account). Runtime failover tries every remaining account for the current model — including across per-model quotas and recovered same-company siblings — before moving to the next model.
4. **Pre-fill & updates:** Fresh setups pre-fill from active, signed-in accounts' verified catalogs (plus Claude's explicit built-in list), placing paid API keys after subscriptions, and require a one-time **Accept suggested order** confirmation before the first run. Adding, removing, disabling, or refreshing a provider updates computed chains and warnings immediately.
5. **Reviewer independence:** Independence compares the canonical model and model vendor, so Claude Opus and Antigravity Opus are treated as the same model (`fresh_session`), never cross-provider.
6. **Migration:** Existing saved flat chains (primary and secondary), switching policies, and model-level / per-routing-role restrictions migrate cleanly once on startup; all flat-ranking writers use the new model-routing API.
7. **Desktop UI:** Roles edits models (and optional effort level per model) only and displays read-only account trails and warnings. Accounts groups native accounts by company and shows an ordered third-party provider list. Vitest and TypeScript typecheck pass.

## 4. Out of Scope

- New provider drivers (for example, Orca Router — supported automatically once a driver exists).
- Editing per-project, per-task, or per-phase routing overrides in the new 3-list UI (existing project/task/phase chains continue to resolve at runtime).
- Changing turn streaming, MCP injection, usage probing, spend budgets, or reset-credit redemption.
- Mobile UI editing of the three lists (mobile reads resolved chains from `tammad`).

## 5. Proposals (Not in Scope)

Ideas considered during design that the owner did **not** request; kept here for future consideration only:

- Passive learning of new Claude Code model IDs from completed turns.
- Clickable account chips in the Roles preview that jump to the Accounts page.
- Automatically appending newly discovered models into roles the user has already customized.
