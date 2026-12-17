# Story D13-6: Desktop Settings UI for Model Routing

**Status:** drafted  
**Priority:** P0  
**PR:** PR B — Routing  
**Architecture:** [MODEL-ROUTING.md §9](../../../architecture/MODEL-ROUTING.md#9-desktop-ui-architecture-appsdesktop) · [Spec §2](../../../spec/MODEL-ROUTING.md#2-what-the-user-sees-and-can-do)

## User Story

As a **Tamma Desktop user**,  
I want clean settings screens for role model order, company account order, and third-party provider order,  
So that I can manage all routing in seconds and see exactly which accounts serve each model.

## Scope

Follow existing Svelte 5 runes, SettingsView, i18n, and accessibility patterns in `apps/desktop/src/lib/components/settings/`:

- **Roles page (`RolesPanel.svelte` + `lib/settings/roles.ts`):**
  - Edit **models only** per role (no accounts in the editable list).
  - Drag-and-drop and keyboard reordering (`ArrowUp`, `ArrowDown`, `Home`, `End`) with screen-reader announcements.
  - Model picker populated from discovered canonical models across enabled accounts (with cost marks `$` / `$$` / `$$$`).
  - Read-only **serving account trail** under each model (`claude → claude-msd → claude-Hamza → antigravity → opencode`), computed by `provider.routing.get`.
  - Inline warning badge when a ranked model has zero serving accounts; top banner when any account failed discovery or a migration notice is present (with dismiss button).
  - Keep per-role allow/deny rules editor and "Use" / "Use all suggestions".
- **Providers / Accounts page (`ProvidersSettingsPanel.svelte` + `providers/`):**
  - Group native accounts by company (`Claude / Anthropic`, `Codex / OpenAI`, `Antigravity & Gemini / Google`, `Kimi / Moonshot`, `GLM / Zhipu`, `Local`) with per-company drag/keyboard account ordering.
  - Add a **Third-party providers** ordered section for multi-vendor and hybrid-serving accounts, with drag/keyboard ordering.
  - Persist company order and third-party order via `provider.routing.set` with CAS conflict reload.
  - Show per-account catalog status badge (`Live`, `Built-in`, `Stale`, `Discovery failed`) + **Refresh models** and **Refresh all** actions.
- **Live updates:** Refresh routing and provider views automatically when `PROVIDER.ACCOUNT.MODELS_REFRESHED`, `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED`, or `PROVIDER_FAILOVER.MODEL_ROUTING.UPDATED` events arrive (preserving unsaved local drafts).
- **Copy & i18n:** Plain-English labels in `catalog.en.ts` passing the repo copy guard.

## Acceptance Criteria

1. **D13-6.AC1 · Model-only Roles UI.** Role cards display and edit canonical models only, show each model's computed account chain read-only, and never mix account pickers into role model rows.
2. **D13-6.AC2 · Grouped native accounts & third-party list.** Accounts page groups accounts by native company with working reorder controls, and renders a separate ordered third-party providers list.
3. **D13-6.AC3 · Warnings and failure states.** An unserved model displays a visible warning on its role card; a failed model discovery displays the plain-English error on the account card and a summary banner on Roles.
4. **D13-6.AC4 · Live refresh on provider change.** Adding, removing, or refreshing a provider updates the Roles model picker and computed account trails without requiring an app restart.
5. **D13-6.AC5 · Quality gates.** `pnpm exec vitest run` and `pnpm run typecheck` pass with zero errors, and keyboard accessibility matches existing `RolesPanel` standards.

## Tests

- Vitest component & logic tests in `apps/desktop/src/lib/components/settings/`:
  - `RolesPanel` tests: model-only add/remove/reorder (drag + keyboard), computed account trail rendering, unserved model warning badge, migration notice dismiss, CAS conflict reload.
  - `ProvidersSettingsPanel` tests: native company grouping, per-company account reorder saving via `provider.routing.set`, third-party provider reorder saving, discovery error/stale badges, and Refresh all action.
  - Reactive event test: `PROVIDER.ACCOUNT.MODELS_REFRESHED` updates displayed models and account trails cleanly when no draft is dirty, and preserves dirty drafts.
- Full `pnpm exec vitest run` and `pnpm run typecheck` clean.
