# Implementation Plan — Story D3-6: Local Cost, Budget Monitor, and Spending Guards

## Scope & Deliverable

Deliver fixed-point accounting and an admission port with cash budget enforcement, concurrent reservation safety and a bounded report API. The target source paths below describe the planned workspace.

## Pre-Reading

- [Story D3-6](./D3-6-local-cost-budget-monitor-and-spending-guards.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Multi-account providers and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Design Decisions

- **D1 — Pin the price and attribution basis per request.** Use integer minor fractions, explicit currency and price catalog version. Price input/output, cache fields and known tool charges according to the active catalog row.
- **D2 — Spend checks reserve atomically.** Enforce project and workflow hard limits in one writer command before dispatch. Reserve conservative bounds and settle actual usage with stable effect/usage IDs.
- **D3 — Keep observed and derived accounting separate.** Distinguish reported charges, estimated or calculated API spend, subscription imputed value and unknown data. A subscription meter does not offset cash spend.

## Implementation Steps

1. **Implement `crates/tamma-providers/src/cost/pricing.rs` and `ledger.rs`** (AC1). Use exact integer arithmetic with defined rounding and overflow checks. Normalize recognized account usage IDs and append correction/supersession entries for late authoritative amounts.

2. **Implement `cost/subscription.rs`** (AC2). Attach a labeled valuation method and source to supported observations. Return usage/window data with no cash value if there is no defensible estimation basis.

3. **Implement `cost/budget.rs` and coordinator integration** (AC3). Freeze price/metering estimates and reserve before provider dispatch in the writer. CAS both budgets, emit denial reason before launch and use deduplicated threshold events.

4. **Implement `cost/settle.rs`** (AC4). Attribute reservations to the pinned effective period, process usage corrections idempotently, and report budget overage/unknown outcomes. Reconcile holds from the effect journal.

5. **Implement `cost/report.rs` and CLI command bindings** (AC5). Materialize partitioned summaries and expose cursor-paged rows with consistent totals at a fixed seq. Wire `tamma cost` and emit lightweight notification projections.

## Data & Schemas

`PriceBookVersion { id, effectiveAt, currency, ratesByDriverModelAndUnit }`; `UsageEntry { usageId, effectId, projectId, workflowId, instanceId, units, category, priceVersion, amountMicros?, currency, occurredAt, corrects? }`; `Budget { scope, period, currency, softLimit, hardLimit, version }`; `SpendReservation { effectId, attemptFence, scopePeriodKeys, amount, state }`. API: `cost.report`, `budget.upsert`, internal `budget.reserve/settle`. Reserve holds in both scope projections against the same effect.

## Events

Emit `COST.USAGE.RECORDED/CORRECTED`, `BUDGET.RESERVE.SUCCEEDED/DENIED`, `BUDGET.ALERT.TRIGGERED`, and `BUDGET.SETTLE.SUCCEEDED/UNCERTAIN`. Identify scope, period, cause and amount/freshness without logging raw prompts, provider keys or billing secrets.

## TDD Test Plan

Write the named fixtures with the affected contract or behavior first. Run them against the normal entry point in the relevant integration harness as well as the isolated unit seam where applicable.

- **`price_math_and_usage_dedup` (AC1).** Assert input/cache/output cases, corrections, late invoice, duplicate usage notifications, missing rates, and signed overflow handling.
- **`subscription_value_separate_from_cash` (AC2).** Compare an API-only report to combined inputs, including a percentage-only quota sample. Assert unchanged cash and separate valuation totals.
- **`concurrent_dual_scope_reservations` (AC3).** Race requests that fit alone and exceed together, test exact cap, active holds and unknown estimates, and replay concurrent soft-threshold crossings.
- **`late_usage_restart_and_period_rollover` (AC4).** Cross a time boundary with in-flight calls, restart with an uncertain hold, then process duplicate and authoritative corrected usage and verify period totals.
- **`cost_report_end_to_end` (AC5).** Enroll scripted API/subscription accounts and compare CLI results and IPC report to a known ledger fixture before and after replay.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Fixed-point API cost | 1 | `price_math_and_usage_dedup` |
| 2 — Subscription valuation | 2 | `subscription_value_separate_from_cash` |
| 3 — Atomic hard cap and soft alerts | 3 | `concurrent_dual_scope_reservations` |
| 4 — Reconciliation and window changes | 4 | `late_usage_restart_and_period_rollover` |
| 5 — Reports and alerts through normal clients | 5 | `cost_report_end_to_end` |

## Dependencies & Sequencing

- [D2-2](../../epic-D2/story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Transactional usage ledger, projections and DCB decisions
- [D3-2](../story-D3-2/D3-2-subscription-cli-and-acp-driver-adapters.md) — Normalized usage and request bounds
- [D3-3](../story-D3-3/D3-3-live-quota-window-probing-and-reset-credits.md) — Quota window and source identity for subscription views
- [D3-4](../story-D3-4/D3-4-ordered-provider-chains-and-automatic-quota-failover.md) — Selection/reservation call site and budget exclusions

Build usage/price ledger and pure counters, then integrate reservation admission, reconciliation and reporting through D3-4.

## Risks & Mitigations

- Actual invoice or late tool charges can exceed estimates. Use conservative bounds and provider caps where supported, expose overage, and stop admitting new charged work while over cap.
- A crashed run can leave held spend stranded. Reconcile from durable effect and usage status, retain holds for uncertain charges, and allow governed explicit resolution.
