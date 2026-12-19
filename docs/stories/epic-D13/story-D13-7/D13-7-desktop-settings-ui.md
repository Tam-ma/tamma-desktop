# Story D13-7: Desktop Settings UI for Model Routing

**Status:** drafted  
**Priority:** P0  
**PR:** PR B — Routing  
**Architecture:** [MODEL-ROUTING.md §9.1](../../../architecture/MODEL-ROUTING.md#91-desktop-settings-ui-appsdesktop) · [Spec §2](../../../spec/MODEL-ROUTING.md#2-what-the-user-sees-and-can-do)

## User Story

As a **Tamma Desktop user**,  
I want clean settings panels for role model order, native company account order, and third-party provider order,  
So that I can manage routing in one place and see the computed account list and any warnings at a glance.

## Scope

Follow existing Svelte 5 runes (`$state`, `$derived`, `$effect`), `SettingsView`, i18n, and accessibility patterns in `apps/desktop/src/lib/components/settings/`:

- **Roles page (`RolesPanel.svelte` + `lib/settings/roles.ts`):**
  - Read and write via `provider.routing.get` / `provider.routing.set`.
  - Edit **models only** per role (no accounts in the editable list), with an optional **Effort** selector per model row (`Default`, `Minimal`, `Low`, `Medium`, `High`, `Extra high`, `Max`), drag-and-drop, and keyboard reordering (`ArrowUp`, `ArrowDown`, `Home`, `End`) + screen-reader announcements. Block removing the last model / saving an empty role with inline validation (`empty-role: block`).
  - Model picker populated from verified canonical models across active accounts (with cost marks `$` / `$$` / `$$$`).
  - Read-only **computed account trail** under each model (`claude → claude-msd → claude-Hamza → antigravity → opencode`).
  - Inline warning badge for any unserved model; clear warning if a non-empty configured role currently has zero served models (`ROLES.UNSERVED`); non-blocking top banners for account discovery failures and the dismissible migration notice.
  - Keep per-role allow/deny rules and one-time **Accept suggested order** confirmation before the first run (`confirm-first`).
- **Accounts page (`ProvidersSettingsPanel.svelte` + `providers/`):**
  - Group native accounts by company (`Claude`, `Codex`, `Antigravity & Gemini`, `Kimi`, `GLM`, `Local`) with per-company account drag/keyboard ordering (defaulting to subscriptions before paid API keys per `paid-after-subs`).
  - Render a **Third-party providers** section ordered by **provider** (e.g., `Antigravity`, `OpenCode`, `OpenRouter`), with internal account ordering inside any third-party provider that has multiple accounts.
  - Save company and third-party order via `provider.routing.set` with CAS conflict handling.
  - Display per-account catalog status badge (`Live`, `Built-in`, `Stale`, `Unsupported`, `Discovery failed`) with **Refresh models** and **Refresh all** buttons.
- **Reactive updates:** Refresh views automatically when `PROVIDER.ACCOUNT.MODELS_REFRESHED`, `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED`, or `PROVIDER_FAILOVER.MODEL_ROUTING.UPDATED` arrives (preserving dirty local drafts).
- **Copy guard & i18n:** Plain-English strings in `catalog.en.ts` passing the copy guard.

## Acceptance Criteria

1. **D13-7.AC1 · Model-only Roles editor with effort selector.** Role cards edit canonical models (and each model's optional effort level) only, display each model's read-only computed account trail (updating Antigravity's displayed variant when effort changes), and never show account pickers inside role model rows.
2. **D13-7.AC2 · Grouped native accounts & provider-level third-party list.** Accounts page groups native accounts by company with working reorder controls, and shows third-party providers ordered by provider (with nested account ordering when a provider has >1 account).
3. **D13-7.AC3 · Warnings and discovery errors.** Unserved models show an inline warning on the role card; failed discoveries show a plain-English error on the account card and a summary banner on Roles.
4. **D13-7.AC4 · Live updates.** Adding, removing, or refreshing a provider updates the Roles model picker and computed account trails automatically without restarting the app.
5. **D13-7.AC5 · Quality gates.** `pnpm exec vitest run` and `pnpm run typecheck` pass with zero errors, and keyboard accessibility matches existing `RolesPanel` standards.

## Tests

- Vitest component & logic tests in `apps/desktop/src/lib/components/settings/`:
  - `RolesPanel` tests: model-only add/remove/reorder (drag + keyboard), per-model effort dropdown saving & readback, read-only account trail rendering, empty-role save blocked with inline validation, unserved model & zero-serving-accounts role warnings, "Accept suggested order" first-run confirmation, migration notice dismiss, CAS conflict reload.
  - `ProvidersSettingsPanel` tests: native company grouping + reorder, third-party provider reorder + nested multi-account reorder, catalog status badges (`Live` / `Built-in` / `Stale` / `Unsupported` / `Failed`), and Refresh all.
  - Reactive event test: `PROVIDER.ACCOUNT.MODELS_REFRESHED` updates displayed models and trails when clean, and preserves dirty drafts.
- Full `pnpm exec vitest run` and `pnpm run typecheck` clean.
