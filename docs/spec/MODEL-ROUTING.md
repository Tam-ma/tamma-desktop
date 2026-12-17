# Model Routing — Product Specification

**Status:** Draft (pending owner review)  
**Owner:** Epic D13  
**Related:** [Model routing architecture](../architecture/MODEL-ROUTING.md) · [Multi-account providers & failover](../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md) · [Epic D13 plan](../stories/epic-D13/README.md)

## 1. Problem and Goal

Today, each role in Tamma Desktop stores a flat list of `(account, model)` pairs. When a user has three Claude accounts, Antigravity, and OpenCode, they have to repeat every account under every model across eight roles. Adding or removing an account forces manual edits across every role.

This spec replaces that flat list with three simple lists the user edits directly. The app discovers which models each provider really offers and computes the exact `(account, model)` order for every role automatically.

Available-model discovery is **P0**. Every list, default, and fallback depends on knowing which models each provider actually serves.

## 2. What the User Sees and Can Do

### 2.1 List 1 — Role Model Order (Settings → AI accounts → Roles)

Each work role (`Chat / Orchestrator`, `Developer`, `Tester`, `Architect`, `Reviewer`, `Writer`, `UX Designer`, `Lead`) has an ordered list of **models only**.

- No account names appear in the editable role list. Example for Orchestrator: `Opus 5.5` → `Gemini 4 Neon` → `GPT 6.2 Sol`.
- Users can add a model, remove a model, and reorder models with drag-and-drop or keyboard arrows (`Up` / `Down` / `Home` / `End`).
- Each model row shows a read-only **serving account chain** computed by the app (for example: `claude → claude-msd → claude-Hamza → antigravity → opencode`). Clicking an account chip jumps to that account on the Accounts page.
- Each model row keeps its cost mark (`$` / `$$` / `$$$`).
- Users can still edit per-role allow/deny rules and use Tamma's suggested model order ("Use" / "Use all suggestions").
- If a model in a role has **no serving account**, the row stays visible with a clear warning badge ("No account offers this model"). The app drops it from the active runtime chain and never fails silently.

### 2.2 List 2 — Native Company Account Order (Settings → AI accounts → Accounts)

Accounts are grouped by their native company (Anthropic / Claude, OpenAI / Codex, Google / Antigravity & Gemini, Moonshot / Kimi, Zhipu / GLM, Local).

- Each company group lists its configured accounts in the user's preferred order. Example:
  - **Claude:** `claude` → `claude-msd` → `claude-Hamza`
  - **Antigravity:** `antigravity`
  - **Codex:** `codex`
- Users can reorder accounts inside each company group with drag-and-drop or keyboard controls.
- Reordering immediately updates the computed account list for every model owned by that company.
- Account details (sign-in, environment variables, keys, folder, accent color, discovered models, manual refresh) stay accessible by selecting an account card.

### 2.3 List 3 — Third-Party Provider Order (Settings → AI accounts → Accounts)

Providers that can serve another company's models appear in a dedicated **Third-party providers** ordered list (for example: `Antigravity` → `OpenCode` → `OpenRouter`, and future routers such as `Orca Router`).

- A provider appears here if it is a multi-vendor provider (such as OpenCode, OpenRouter, Pi, Cursor) or a hybrid native provider that advertises another company's models (such as Antigravity serving Claude Opus).
- Users can reorder third-party providers with drag-and-drop or keyboard controls.
- When a provider serves a model from its own native company (for example, Antigravity serving Gemini 4 Neon), it counts as **native** for that model. When it serves another company's model (for example, Antigravity serving Claude Opus 5.5), it counts as **third-party** and follows the third-party order.

### 2.4 Computed Account Order Per Model

The user never hand-builds per-model account lists. The app computes them deterministically:

1. **Native company accounts first**, in the company's saved order — only accounts that are enabled, active, and actually offer that model.
2. **Third-party providers next**, in the user's third-party order — only providers that are enabled, active, and actually offer that model (never repeating an account already included as native).

Example with Claude (`claude`, `claude-msd`, `claude-Hamza`), Antigravity (serves Neon and Opus), and OpenCode (serves Opus and Neon):

- **Opus 5.5:** `claude` → `claude-msd` → `claude-Hamza` → `antigravity` → `opencode`
- **Gemini 4 Neon:** `antigravity` → `opencode`

When a role orders `Opus 5.5` → `Gemini 4 Neon`, the runtime tries all eligible Opus accounts in order (native accounts first, then third-party), and only moves to Gemini 4 Neon when every Opus account is exhausted, cooling down, or unavailable.

### 2.5 Pre-Fill on Setup and Auto-Update on Changes

- **Pre-fill:** When a user has no saved role model orders yet, Tamma pre-fills each role using the shipped suitability table (`roles/suggestions.json`) filtered to models that at least one added, signed-in account really offers. Models nobody offers are never pre-filled.
- **Provider added or signed in:** Tamma discovers the account's models automatically. It places the account at the end of its native company group (and at the end of the third-party list if it serves other companies' models). Newly available non-weak models are appended to the end of matching roles that were not explicitly declined by the user, with a one-time notice.
- **Provider removed or disabled:** The app removes it from computed model chains immediately. If a ranked model now has zero serving accounts, that model stays in the role list with a visible warning rather than disappearing silently.
- **Model catalog changes:** When a scheduled or manual refresh adds or drops a model from an account, computed chains update immediately. Newly unserved models show a warning. Newly available models appear in the model picker and auto-update eligible roles.
- **User edits win:** Reordering or removing a model from a role is never undone by a later refresh or provider addition.

### 2.6 Available-Model Discovery (P0)

- Discovery runs automatically:
  - right after an account is added (non-blocking),
  - right after sign-in completes,
  - on daemon startup for empty, failed, or stale catalogs,
  - on a recurring background schedule while the daemon runs.
- Users can trigger **Refresh models** on any single account or **Refresh all** across accounts at any time.
- Every account shows its catalog status plainly:
  - **Live** (with relative last-checked time and model count),
  - **Built-in list** (for tools that have no quiet list command, such as Claude Code),
  - **Stale (using last known list)** when a refresh failed after a prior good read,
  - **Discovery failed** with a plain-English reason (for example: "Not signed in", "Provider is unavailable", "Provider returned no models", "Tool output could not be read").
- Silent empty lists are forbidden. If a driver returns zero models or unreadable output, the app records a discovery failure loudly in UI, logs, and events.

### 2.7 Warnings

The UI surfaces clear, plain-English warnings in four cases:

1. **Unserved model in a role:** A model ranked in a role is not offered by any enabled, active account. It is skipped at runtime and flagged on the role card with the reason ("No enabled account offers Opus 5.5").
2. **All models in a role unserved:** The role cannot run until the user adds a serving account, enables an existing account, or changes the role's models.
3. **Discovery failure:** Shown on the affected account card and summarized as a non-blocking banner on the Roles page if any account failed discovery.
4. **Migration notice:** One-time dismissible notice after upgrading from older flat `(account, model)` chains, linking to Roles and Accounts so the user can review the migrated lists.

## 3. Acceptance Criteria

### AC1 — Discovery Reliability (P0)
- Every supported driver (`claudeAgent`, `codex`, `antigravity`, `opencode`, `acpRegistry:*` including Kimi and GLM, `openrouter`, `anthropicApi`, `openaiApi`, `pi`, `ollama`, `lmstudio`) has a documented discovery path and fixture tests covering valid output, empty output, auth failure, and malformed output.
- Adding an account triggers background discovery without blocking registration.
- Scheduled background refresh updates stale catalogs while the daemon is running, with backoff for failing accounts.
- A failed discovery never silently stores an empty list without recording an error and emitting a failure event. If a prior live catalog exists, it is retained with a stale indicator alongside the error.

### AC2 — Canonical Model Identity
- Different provider spellings of the same model map to one canonical model (for example: Claude `claude-opus-5-5` / `opus`, Antigravity `claude-opus-5-5-high`, OpenCode `opencode/claude-opus-5-5`, OpenRouter `anthropic/claude-opus-5-5` all map to canonical `anthropic / claude-opus / 5.5`).
- Effort and variant suffixes (`-high`, `-medium`, `-low`, `-minimal`, `-xhigh`, `-max`, `[1m]`, release dates) are separated from the canonical model identity and preserved so the resolver sends the exact provider-native model ID on dispatch.
- Unknown and local models (such as Ollama `qwen2.5:7b`) receive a deterministic fallback identity and never collide across unrelated models.

### AC3 — Pure Routing Resolution
- Given role model order, native company account orders, third-party order, and discovered account catalogs, a pure resolver derives the exact flat `ProviderChain` (`Vec<ChainEntry>`) used by the existing runtime.
- For every model in a role, native company accounts appear in company order before third-party accounts in third-party order.
- When a native account runs out of quota, failover moves to the next native account for the same model, then to third-party accounts serving that model, and only then to the next model in the role.
- Existing same-company subscription guard, weak-model guard, context-window check, and reviewer independence continue to work without regression.
- Any ranked model offered by no enabled account is omitted from `ProviderChain.entries` and returned as an explicit warning.

### AC4 — Pre-Fill and Automatic Updates
- With no saved routing config, roles are pre-filled using only models discovered on configured accounts.
- Adding a provider immediately places it into its company group (and third-party list when applicable) and updates computed model chains once discovery completes.
- Removing or disabling a provider updates computed chains immediately and raises warnings for any newly unserved models.
- Removing a model from a role is remembered so later refreshes do not re-add it.

### AC5 — Migration of Saved Chains
- Existing flat `ChainConfig.chains` saved before this release migrate automatically once on startup into role model orders, company account orders, and third-party order.
- Existing `SwitchPolicy` settings (mode, threshold, auto-return) and role allow/deny rules are preserved verbatim.
- Running startup again does not re-run or overwrite user edits made after migration.

### AC6 — Desktop Settings UI
- Roles page edits models only (no accounts in the editable list), displays computed account chains per model, and displays unserved-model warnings.
- Accounts page groups native accounts by company with per-company ordering, plus a separate ordered list for third-party providers.
- Discovery status and errors are visible per account with one-click refresh.
- All keyboard reordering, accessibility announcements, TypeScript typecheck, and Vitest suites pass.

## 4. Out of Scope

- Building new provider drivers (for example, an Orca Router driver is not built here; the third-party list supports any configured multi-vendor provider automatically once a driver exists).
- Changing the low-level turn execution, streaming, MCP injection, or context-handoff engines (`turns.rs`, `handoff.rs`).
- Rewriting usage probing, spend budgets, or the pricing table schema (`pricing/prices.json`).
- Per-project overrides in the new 3-list UI (existing project-scoped chains continue to resolve at runtime during migration; UI editing of project overrides can be added later).
- Mobile companion app editing of the three routing lists (mobile reads the resolved chains from `tammad` automatically).
- Automatic redemption of provider reset credits.
