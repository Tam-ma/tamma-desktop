# Story D6-4: Provider Account Switcher & Quota Failover UX

Status: drafted

## User Story

As a **multi-subscription optimizer running several personal accounts (Claude ×2,
Codex Pro, Antigravity, Kimi, GLM, OpenCode…) against weekly and session caps**,
I want **a multi-account picker with accent colors and live session/weekly quota
bars, a drag-to-order provider chain builder per role/phase, an inline
quota-failover banner with an inspectable `ContextHandoff` summary, and an
explicit banked reset-credit redemption flow**,
So that **I always see which account is doing what and how close each window is
to exhaustion, I control the failover order (and can pre-empt it), I can inspect
exactly what context survived a handoff, and I can spend banked credits as a
deliberate, receipted decision — while the daemon keeps automatic failover
running underneath.**

## Priority

P0 — multi-account subscription rotation with automatic quota failover is
TammaDesktop's flagship differentiator (PRODUCT-SPEC §1 tension 1, §3.2; the
competitive matrix's top row). The UX half is what makes it usable rather than
a config file.

## Scope

**In scope:**

- `ProviderAccountChip` + the **multi-account picker** (composer context bar,
  status bar, account switch command): accent colors, display names, live
  quota popovers, "auto — chain follows role" default, manual switch with
  recorded reason.
- **Quota widgets**: `QuotaBar` (session/weekly/monthly, `resetsAt`,
  approaching/exhausted/unknown states), `BudgetRing`, the Cost & Quotas
  inspector tab (per-account grid, spend, failover trail).
- The **provider chain builder**: per-role/phase ordered account chains,
  drag-reorder with honest effect preview, add/remove/enable-disable, save
  through the daemon config surface (audited).
- The **inline failover banner/toast** (`FailoverNotice`): active handoff,
  completed handoff with `ContextHandoff` summary inspection (delta summary +
  workspace checkpoint), reverted handoff (quota reset), mid-workflow toast.
- **Banked reset-credit redemption**: visibility of banked credits, explicit
  redeem action with receipt (`QUOTA.CREDIT.REDEEMED`), cost-history entry.
- Status-bar quota/failover slot data wiring (the D6-2 shells).

**Out of scope:**

- The failover *engine* — probers, chain evaluation, `ContextHandoff`
  construction, thread-handle retention (D3 owns; this story renders and
  writes through its seams).
- Account onboarding/accent *assignment* flow (D6-1 owns; this story consumes
  the persisted accents).
- Mobile Cost tab (D7-4 consumes the RN twins of `QuotaBar` /
  `FailoverNotice` / `BudgetRing` defined in the design system).
- BYOK API-key cost accounting beyond the BudgetRing's display (D3).

## Acceptance Criteria

1. **Multi-account picker.** The picker lists all configured
   `ProviderInstanceId`s (driver icon, accent dot, display name, live session
   quota, state icon); selecting sets the conversation/account context via
   the daemon command with a rendered confirmation; "auto — chain follows
   role" is the default and clearly distinct from a pinned pick.
2. **Accent identity.** Accent colors + display names assigned in D6-1 render
   in every placement (picker, composer chip, status bar, DAG node chips,
   failover notices); two accounts of the same driver are always visually
   distinct.
3. **Live quota bars.** Session/weekly/monthly `QuotaBar`s render
   `usedPercent` + `resetsAt` from the usage-window projection, updating on
   probe deltas; ≥ 90 % renders amber with the next chain account named; 100 %
   renders exhausted; unprobed renders hatched `unknown` — never fake zero.
4. **Manual switch is explicit and receipted.** "Switch now" on a running
   workflow's account sends the switch command with `reason: 'manual'` and
   renders the daemon's receipt; the audit trail distinguishes manual from
   automatic switches (`PROVIDER.INSTANCE.SWITCHED` reason field), and the UI
   labels them differently everywhere they appear.
5. **Chain builder.** Per role/phase, the chain renders as an ordered list of
   accounts; drag (and keyboard move) reorders with a live effect preview
   ("architect chain: claude_work → sol_6.2 → gemini_4_neon"); add/remove/
   enable-disable per row; save persists through the config surface and emits
   the audited chain change; invalid chains (duplicate account in one chain,
   empty chain for an active role) are blocked with the exact reason.
6. **Inline failover banner.** A failover event renders within 200 ms: `⇄
   <from> → <to>` + reason (quota window exhausted / sustained errors) +
   resets note; the active-handoff state shows honest in-progress semantics;
   the completed state links the `ContextHandoff` summary.
7. **ContextHandoff inspection.** The summary opens as a dialog rendering the
   handoff's delta summary and workspace checkpoint (what the outgoing account
   was doing, what the incoming received, thread-handle retention note) from
   the D3 artifact — read-only, mono-formatted, scrollable, copyable.
8. **Failover trail.** The Cost & Quotas tab lists the session's failover
   history (time, accounts, reason, handoff id) and the status-bar ⇄ count
   hover opens the same trail compactly.
9. **Banked reset-credit redemption.** When credits exist, an explicit
   "redeem" affordance (Cost tab + account popover) shows the credit balance,
   its origin window, and applies on the target account with a confirm;
   redemption is receipted (`QUOTA.CREDIT.REDEEMED`) and appears in cost
   history. Redemption is never automatic and never offered when the balance
   is zero (no dead UI).
10. **BudgetRing.** The project's spend cap renders consumption by period
    (day/week/month selector); ≥ 90 % amber; exceeded renders destructive
    with the daemon's gating note (the ring reports; the daemon gates).
11. **Honest states.** Every async path renders explicit states: probing
    (hatched), stale (timestamp "last probed 14:02"), errored (daemon reason
    verbatim), chain-unsaved (dirty marker with revert affordance).
12. **A11y & i18n.** QuotaBar is an ARIA `meter` (or `aria-valuetext`
    "unknown"); the picker is a menu with per-item labels carrying name +
    state + percents; the chain builder is fully keyboard-reorderable with
    announcements; all strings externalized; no color-only signals anywhere
    (state icons always present).
13. **Universal all-provider usage & limits dashboard (zero limitation).** Every
    configured provider and account — not only a subset of drivers — renders
    usage/limit cards in the Cost & Quotas view with explicit provenance badges
    (`Live` for Tier 1 upstream probers, `Observed` for Tier 2 passive
    header/turn telemetry, `Local Plan` for Tier 3 user-configured rolling caps
    such as opaque subscriptions or Ollama/LM Studio). Includes a quick inline
    editor to configure rolling plan caps (`5h` / `daily` / `weekly` / `monthly`
    + reset schedule), pooled aggregate bars per provider group and per role
    chain, burn-rate exhaustion ETA alongside `resetsAt`, and 7d/30d historical
    usage charts by provider, account, model, project, and workflow.

## Dependencies

- **D3** — usage-window probers + `usage_windows` projection, failover engine +
  events, `ContextHandoff` artifacts + read API, chain config surface,
  banked-credit model + redeem command, cost/budget monitor.
- **D6-1** — accent/displayName persistence (consumed).
- **D6-2** — status-bar slot wiring (this story fills the shells).
- **D5** — Cost & Quotas inspector tab shell, popover framework, settings
  surface (chain builder home), drag-and-drop foundation.
- **D6-5** — honest-state gallery + toast contract (failover toast).
- **D6-6** — meter a11y contract + strings.
- **D7-4** — RN twins consumption (Cost tab).
- **Design corpus** — DESKTOP §8.2/§9.6/§10.2–§10.3, MOBILE §3.4,
  DESIGN-STORIES J-07 + P-05 prototype, DESIGN-SYSTEM §4.7–§4.10.

## Estimated Effort

5–7 days

## Dev Notes

- The failover engine is D3's; this story's rule is **render the engine, never
  emulate it**: no client-side "what would fail over next" computation — the
  next-chain-account string comes from D3's projection (used in the amber
  tooltip, AC3).
- Manual vs automatic switch is a first-class distinction in events, UI, and
  copy — the audit story a user tells later must be unambiguous.
- The chain builder edits *config*, which affects future dispatch — the effect
  preview must say so honestly (no pretense of retroactive effect on running
  workflows; contrast with D6-2's dial toast semantics).
- Quota probes are periodic; bars render staleness (AC11) rather than
  pretending realtime. The "last probed" timestamp is part of trust.
- `ContextHandoff` summaries can be large — the dialog paginates/caps
  (blob-backed, the SYSTEM-DESIGN payload-hygiene doctrine); never block the
  banner on the summary fetch (banner renders from the event, dialog fetches).
- P-05 prototype walkthrough (chain drag + handoff inspect) is the pre-work
  gate; drag interactions are the one place this story spends motion budget —
  snap defaults everywhere else (DESIGN §14.5).

## Change Log

| Date | Version | Changes | Author |
| ---- | ------- | ------- | ------ |
| 2026-11-26 | 1.0.0 | Initial story creation | Design sub-agent |
