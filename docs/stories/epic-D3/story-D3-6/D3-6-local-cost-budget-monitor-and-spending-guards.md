# Story D3-6: Local Cost, Budget Monitor, and Spending Guards

Status: drafted

## User Story

As a **developer combining paid API calls with subscriptions**,  
I want accurate local spend tracking, alerts, and hard budget admission,  
So that I can see each project's and workflow's costs and avoid admitting work that exceeds my configured cash budget.

## Priority

P1 — Cost visibility and hard limits complete paid API routing in the desktop alpha

## Scope

Versioned price calculation, API/BYOK usage ledger, imputed subscription valuation, project/workflow accounting, atomic reservations, alerts and local reports.

## Architectural Context

Provider-reported totals, calculated API spend, and subscription valuation remain individually labeled. The daemon's writer arbitrates reservations across all concurrent selectors. [Multi-account providers and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Acceptance Criteria

1. **Fixed-point API cost.** Known token/cache/tool usage calculates a deterministic amount from its pinned price version. A reported charge can supersede a prior estimate without double billing. Missing price is shown as unknown.

2. **Subscription valuation.** Subscription usage or inferred token value is separately queryable and labeled. It does not increase or reduce the cash-budget total. Reports tolerate quota-only and unavailable metering.

3. **Atomic hard cap and soft alerts.** Concurrent admissions respect both project and workflow hard limits. Crossing a soft limit emits one alert per threshold, scope, period and budget version. Unknown finite bounds are denied under an active hard cap.

4. **Reconciliation and window changes.** Final metering settles or adjusts charges once and releases unused holds. Uncertain effects retain holds across restart. A period boundary cannot silently move an in-flight charge into a different budget bucket.

5. **Reports and alerts through normal clients.** CLI/desktop report shows project and workflow breakdowns, time range, amount category, currency and data gaps. Reservations, denials and soft alerts are traceable to the originating attempt without leaking secret fields.

## Technical Notes

Compare in the budget's configured currency and reject unsupported currency combinations unless a versioned conversion policy exists. Retain negative ledger corrections as append-only adjustments to prior entries.

## Dependencies

- [D2-2](../../epic-D2/story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Transactional usage ledger, projections and DCB decisions
- [D3-2](../story-D3-2/D3-2-subscription-cli-and-acp-driver-adapters.md) — Normalized usage and request bounds
- [D3-3](../story-D3-3/D3-3-live-quota-window-probing-and-reset-credits.md) — Quota window and source identity for subscription views
- [D3-4](../story-D3-4/D3-4-ordered-provider-chains-and-automatic-quota-failover.md) — Selection/reservation call site and budget exclusions

## Estimated Effort

7–9 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
