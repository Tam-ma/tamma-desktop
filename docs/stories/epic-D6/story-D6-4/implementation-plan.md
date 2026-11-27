# Implementation Plan — Story D6-4: Provider Account Switcher & Quota Failover UX

## Scope & Deliverable

When this story is done, the desktop renders the full multi-account UX: the
**account picker** (`ProviderAccountChip` menu — composer context bar, status
bar, `command.account.switch` palette entry) with accents + live quota popovers
and the "auto — chain follows role" default; the **provider chain builder**
(per-role/phase ordered chains, drag + keyboard reorder, effect preview, audited
save); the **quota widget family** (`QuotaBar` with hatched-unknown/approaching/
exhausted states, `BudgetRing`, the Cost & Quotas inspector tab grid + failover
trail); the **inline failover banner/toast** (`FailoverNotice` in banner, toast,
and row variants) with the **`ContextHandoff` inspection dialog**; and the
**banked reset-credit redemption** flow. Status-bar quota/failover slots (D6-2's
shells) get their live data. RN twins for `QuotaBar`/`FailoverNotice`/
`BudgetRing`/`ProviderAccountChip` ship in `ui-shared` for D7-4. All state flows
from D3's projections (`usage_windows`, failover events, `ContextHandoff`
artifacts, chain config, credits); all writes go through D3's commands.

## Pre-Reading

- `docs/stories/epic-D6/story-D6-4/D6-4-provider-account-switcher-and-quota-failover-ux.md`
- `docs/design/DESKTOP-UI-UX-DESIGN.md` §8.2 (composer context bar), §9.6 (Cost
  & Quotas tab), §10.2–§10.3 (status-bar quota/failover), §14.5 (motion budget)
- `docs/design/MOBILE-COMPANION-UX-DESIGN.md` §3.4 (mobile Cost tab — twin
  parity target)
- `docs/design/DESIGN-STORIES.md` J-07 (UX ACs), P-05 prototype, §6 gates
- `docs/design/DESIGN-SYSTEM-AND-COMPONENTS.md` §4.7 `ProviderAccountChip`,
  §4.8 `QuotaBar`, §4.9 `FailoverNotice`, §4.10 `BudgetRing`, §6 (meter a11y)
- `docs/spec/PRODUCT-SPEC.md` §3.2 (driver/instance separation, quota windows,
  chains, `ContextHandoff`, banked credits), §5
- `docs/architecture/SYSTEM-DESIGN.md` §2 ADR-D4 (multi-account isolation +
  failover model), §5 (subscription partitioning), payload-hygiene in ADR-D2
  (blob-backed large summaries)
- Sibling plans: D3 (probers, `usage_windows`, failover engine + events,
  `ContextHandoff` artifact + read API, chain config, credits, budget monitor),
  D6-1 (accents), D6-2 (status-bar slots), D5 (inspector tab, popovers,
  settings, dnd), D6-5 (toast contract, honest-states gallery), D6-6 (a11y/
  strings), D7-4 (RN consumption)

## Design Decisions

- **D1 — Render the engine, never emulate it.** The client computes nothing
  about failover order or next-account; every "next: kimi_k3.1_pro" string,
  chain position, and effect preview comes from D3 projections/config reads.
  This story's tests mock those projections and assert pass-through only.
- **D2 — One picker, many triggers.** The account picker is a single component
  consumed by the composer context bar, status-bar chip, palette command, and
  workflow detail (mobile J-07.2 twin in D7-4). Picking "auto" is a first-class
  choice equal to pinning an instance — persisted per-conversation (composer)
  or per-workflow (detail), never silently global.
- **D3 — Manual switch is a command with a reason, visibly different from
  automatic failover.** `provider.instance.switch {workflowId?, instanceId,
  reason: 'manual'}` → `PROVIDER.INSTANCE.SWITCHED` (reason tag). The UI labels
  manual switches "you switched" and automatic ones "quota failover" in every
  surface they appear (banner, trail, audit) — the distinction is the product's
  honesty contract (AC4).
- **D4 — Chain builder edits config with preview-then-save.** Reorders are
  local-until-saved (dirty marker + revert, AC11); save →
  `config.chain.set {role, orderedInstanceIds}` → audited event; the preview
  line is generated from the current local order + D3's eligibility data
  (exhausted instances flagged inline). Validation (duplicates, empty active
  role) blocks save with the exact rule name.
- **D5 — Banner-from-event, dialog-from-fetch.** `FailoverNotice` renders from
  the failover *event* (fast, bounded fields); the `ContextHandoff` dialog
  fetches the artifact (may be blob-backed and large; paginated, mono
  rendering, copy button). The banner is never blocked by the fetch (Dev Note
  in the story).
- **D6 — Quota staleness is rendered.** Bars carry `lastProbedAt`; > 60 s stale
  renders the timestamp; unknown renders hatched. No interpolation, no
  optimistic decay.
- **D7 — RN twins in `ui-shared`** (same pattern as D6-3's D7): prop contracts
  shared, per-platform files, contract harness in CI.

## Implementation Steps

1. **CREATE `packages/contracts/src/rpc/providers-ux.ts`** — `UsageWindow
   {instanceId, window: 'session'|'weekly'|'monthly', usedPercent: number|null,
   resetsAt?: string, lastProbedAt: string, state: 'ok'|'approaching'|
   'exhausted'|'unknown'}`, `ProviderChain {role, orderedInstanceIds,
   eligibility: Record<id, {eligible, reason?}>}`, `FailoverEventView
   {from, to, reason: 'quota'|'errors', window?, resetsNote, handoffId?,
   phase: 'active'|'completed'|'reverted', occurredAt}`, `ContextHandoffSummary
   (paginated)`, `CreditBalance {instanceId, amount, originWindow}`,
   `Budget {spent, cap, period}`.
2. **CREATE/EXTEND primitives** (`packages/ui-shared` + desktop): finalize
   `ProviderAccountChip` (picker menu variant), `QuotaBar` (ARIA meter +
   hatched unknown + lastProbedAt), `BudgetRing`, `FailoverNotice` (banner/
   toast/row variants) per design-system §4.7–§4.10; RN twins + contract
   harness.
3. **CREATE `apps/desktop/src/features/accounts/AccountPicker.tsx`** — menu
   (keyboard-navigable, per-item full labels), auto-vs-pin semantics, quota
   popover per item; wired to the composer context bar (D5 seam), status-bar
   chip, and `command.account.switch`.
4. **CREATE `apps/desktop/src/features/accounts/useAccountSwitch.ts`** — the
   manual-switch command wrapper (receipt, error verbatim); distinct labels
   for manual/automatic in result states.
5. **CREATE `apps/desktop/src/features/chains/ChainBuilder.tsx`** — per-role
   chain editor (dnd + keyboard move with announcements), effect preview line,
   dirty/revert, validation, save via `config.chain.set`; home: Settings
   surface (D5) + palette `command.chains.edit`.
6. **CREATE `apps/desktop/src/features/cost/CostQuotasTab.tsx`** — the
   inspector tab: account grid (chips + all three window bars + lastProbedAt),
   BudgetRing with period selector, spend sparkline (projection), failover
   trail (row variant of `FailoverNotice` + handoff dialog), credits section
   (balance + redeem).
7. **CREATE `apps/desktop/src/features/failover/FailoverBanner.tsx` + toast
   registration** — event-driven banner/toast (≤ 200 ms render), hover/expand
   trail, handoff dialog (D5); wire the status-bar ⇄ count + hover trail
   (fills D6-2's slot).
8. **CREATE `apps/desktop/src/features/credits/RedeemCredit.tsx`** — explicit
   redeem (balance display, origin window, confirm, receipt
   `QUOTA.CREDIT.REDEEMED`, cost-history entry); zero-balance renders nothing
   (no dead UI).
9. **MODIFY status bar (D6-2 shells)** — live quota bars + failover count with
   amber thresholds and next-account tooltips (from D3 projections).
10. **CREATE tests + P-05 walkthrough note** (`story-D6-4/design-review.md`).

## Data & Schemas

- **No daemon schema changes.** Consumed: `usage_windows`, `provider_instances`
  (accents/names), chain config, failover events + `ContextHandoff` artifacts
  (blob-backed), credits, budget (all D3). Caused writes: `command_receipts`
  rows via switch/redeem/chain-save commands.
- **Wire schemas** as in step 1; handoff summaries paginate (128 rows/window
  doctrine, cursor).
- **Client-local:** chain-builder dirty order (until save/revert); nothing
  else durable.

## Events

- **Consumed (projections/deltas):** `PROVIDER.USAGE.WINDOW.SAMPLED` (bars),
  `PROVIDER.FAILOVER.STARTED` / `PROVIDER.FAILOVER.COMPLETED` /
  `PROVIDER.FAILOVER.REVERTED` (banner/trail), `PROVIDER.INSTANCE.SWITCHED`
  (manual/automatic distinction), `PROVIDER.INSTANCE.STATE.*` (picker states),
  `PROVIDER.CHAIN.UPDATED` (builder + preview), `QUOTA.CREDIT.BANKED` /
  `QUOTA.CREDIT.REDEEMED` (credits), `BUDGET.*` (ring).
- **Caused (daemon-side via commands):** `PROVIDER.INSTANCE.SWITCHED`
  (reason `manual`), `PROVIDER.CHAIN.UPDATED` (builder save),
  `QUOTA.CREDIT.REDEEMED` (redeem).
- **Emitted client-side:** none.

## TDD Test Plan

Vitest + RTL; contract tests; RN harness; one Playwright flow test.

- **`AccountPicker.test.tsx`** — full labels (name + state + percents);
   auto-vs-pin render + persistence scope; live update on usage delta; unknown
   window renders hatched + "last probed 14:02" staleness. **AC1/2/3/11.**
- **`useAccountSwitch.test.ts`** — manual switch: command with
   `reason: 'manual'`, receipt render, error verbatim; the audit label
   distinguishes manual vs automatic fixtures. **AC4.**
- **`ChainBuilder.test.tsx`** — drag + keyboard reorder both mutate local
   order; preview regenerates; duplicate/empty validation blocks save with
   rule name; dirty marker + revert; save calls `config.chain.set` once with
   the full order; announcements on keyboard moves. **AC5/12.**
- **`QuotaBar.test.tsx`** — meter ARIA (valuenow / valuetext "unknown");
   89/90/100 % → ok/amber/exhausted; resetsAt in label; RN twin contract.
   **AC3/12.**
- **`FailoverBanner.test.tsx`** — renders within 200 ms of the event fixture;
   active/ completed/ reverted states; banner renders without the handoff
   fetch resolving; dialog renders the paginated summary + copy; toast variant
   registered on the shared queue. **AC6/7.**
- **`FailoverTrail.test.tsx`** — Cost tab trail rows (time/accounts/reason/
   handoff id); status-bar count + hover opens compact trail. **AC8.**
- **`RedeemCredit.test.tsx`** — positive balance renders affordance; confirm →
   receipt + history entry; zero balance renders nothing; double-click
   idempotent via commandId. **AC9.**
- **`BudgetRing.test.tsx`** — period selector; 89/90/100 %+ states; exceeded
   note text from the daemon's gating payload. **AC10.**
- **`providers-ux.contract.test.ts`** — Zod round-trips; fail-closed on
   unknown enum values (state → `unknown`).
- **`failover-flow.e2e.ts` (Playwright)** — fixture event → banner → handoff
   dialog → trail; manual switch from workflow detail → labeled receipt;
   keyboard-only chain edit + save. **AC4/5/6/7/12.**
- **`strings.test.ts`** — zero inline literals (feature + twins).

## Definition of Done (DoD)

| AC | Satisfied by step(s) | Verified by |
|---|---|---|
| 1 account picker + auto default | 3 | `AccountPicker.test.tsx` |
| 2 accent identity everywhere | 2, 3, 6 | placement snapshots |
| 3 live quota bars + thresholds | 2, 6, 9 | `QuotaBar.test.tsx` |
| 4 manual switch receipted + labeled | 4 | `useAccountSwitch.test.ts`, e2e |
| 5 chain builder | 5 | `ChainBuilder.test.tsx` |
| 6 inline failover banner | 7 | `FailoverBanner.test.tsx` |
| 7 ContextHandoff inspection | 7 | `FailoverBanner.test.tsx` (dialog) |
| 8 failover trail (tab + status bar) | 6, 7, 9 | `FailoverTrail.test.tsx` |
| 9 banked-credit redemption | 8 | `RedeemCredit.test.tsx` |
| 10 BudgetRing | 2, 6 | `BudgetRing.test.tsx` |
| 11 honest states (probing/stale/dirty) | 2, 5, 6 | across suites |
| 12 a11y + i18n | 2, 3, 5 | meter/menu/reorder announcements, strings |

## Risks & Mitigations

- **D3's projection names drift.** Mitigation: contracts-first + facade (the
  established pattern); fail-closed rendering (unknown states degrade visibly).
- **Quota prober cadence makes bars feel dead.** Mitigation: staleness
  rendering (D6) is the honest answer — resist fake liveness; surface probe
  interval in the tooltip so the cadence is discoverable.
- **DnD frameworks fight the 60 fps budget on large chains.** Mitigation: chains
  are small (≤ 8 rows typical); keyboard reorder is the primary a11y path and
  the perf-safe one; dnd is progressive enhancement with the snap-motion
  defaults.
- **`ContextHandoff` artifacts larger than the 1 MiB frame.** Mitigation:
  paginated fetch (D5); the dialog streams pages; the banner never waits.
- **RN twin parity debt.** Mitigation: contract harness in CI (same rule as
  D6-3's twins); design-system governance requires same-PR fixture updates.

## Effort Breakdown

| Step(s) | Work | Days |
|---|---|---|
| 1–2 | contracts + primitives (+ twins) | 1.0 |
| 3–4 | picker + manual switch | 0.75 |
| 5 | chain builder | 1.0 |
| 6 | Cost & Quotas tab | 1.0 |
| 7 | failover banner + handoff dialog + status-bar wiring | 0.75 |
| 8 | credits redemption | 0.5 |
| 9–10 | status-bar data + suites + e2e + P-05 note | 1.0 |
| **Total** | | **6.0** (story estimate: 5–7 days) |
