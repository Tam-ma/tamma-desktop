# Implementation Plan — Story D3-3: Live Quota Window Probing and Reset Credits

## Scope & Deliverable

Publish per-account usage windows, source-level health and a recoverable explicit reset-credit command with quota projection updates. The target source paths below describe the planned workspace.

## Pre-Reading

- [Story D3-3](./D3-3-live-quota-window-probing-and-reset-credits.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Multi-account providers and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)
- [t3code quota contract](../../../../../t3code/packages/contracts/src/providerUsageLimits.ts)

## Design Decisions

- **D1 — Version observation metadata separately.** Keep the upstream-style envelope and attach authoritative source identity, generation and freshness outside it.
- **D2 — Stable IDs and same-generation merges.** Full refresh replaces windows. Sparse deltas merge by stable ID. Failures only retain matching-generation last-good data.
- **D3 — Serialize redemption by credit and account.** Pin the displayed credit and use the durable effect path for dispatch, reconciliation and refresh.

## Implementation Steps

1. **Implement `crates/tamma-providers/src/usage/contracts.rs` and TS fixtures** (AC1). Validate enums, timestamps and bounds, carry optional external link and credit data, and derive eligibility from source-scoped windows. Expose a redacted report through IPC.

2. **Implement `usage/reducer.rs`** (AC2). Order observations by source epoch and issued revision, CAS against active account generation, and keep last-success separately. Publish projection delta on accepted observation.

3. **Implement `usage/poll.rs`** (AC3). Use fakeable monotonic timers for scheduling, convert UTC reset hints on receipt, coalesce manual refresh and pause disabled accounts. Record auth/unsupported without retry storms.

4. **Implement `usage/cliproxy.rs` and mapping commands** (AC4). Use an explicitly configured endpoint and credential ref, bounded response and host validation, validate source account identity/capability, and keep remote PII out of event diagnostics.

5. **Implement `usage/credits.rs`** (AC5). Persist credit intent under source/account/credit identity, enforce generation and expiry, map upstream outcomes and schedule post-confirmation refresh. Reconcile ambiguity with upstream receipt or re-observation without blind resend.

## Data & Schemas

`ServerProviderUsageLimits { checkedAt, windows[], zeroSpendCap?, credentialFingerprint?, resetCredits?, externalUsage?, unavailable? }`. Windows have stable `id`, `kind` (session/weekly/monthly/other), `label`, optional model/provider scopes, `usedPercent`, `resetsAt?`, `windowDurationMins?`. `resetCredits` stores counts, expiries, next ID and option IDs. `UsageLimitSourceSnapshot { sourceId, kind: cliproxy, endpoint, checkedAt, accounts[], error? }`. Redemption binds account/credit IDs, target generation and command UUID.

## Events

Emit `QUOTA.OBSERVE.SUCCEEDED/FAILED` and `QUOTA.CREDIT.REQUESTED/SUCCEEDED/FAILED/UNCERTAIN` through the store with instance/source tags, normalized windows or effect ID. UI reports checked and last-known-good timestamps.

## TDD Test Plan

Write the named fixtures with the affected contract or behavior first. Run them against the normal entry point in the relevant integration harness as well as the isolated unit seam where applicable.

- **`usage_contract_and_scope_matrix` (AC1).** Decode all window kinds, invalid percentages, model-specific weekly cap, valid zero-spend cap and missing reset instant.
- **`observation_merge_and_generation` (AC2).** Race old and new probes around re-auth; assert sparse merge, empty replacement, failed last-good view, unsupported clear and old-generation rejection.
- **`poll_backoff_and_reset_clock` (AC3).** Advance fake clocks across resets, timeouts and credential change. Track simultaneous probes and verify no hidden browser/session/paid-turn effects.
- **`hub_origin_and_mapping_fixture` (AC4).** Ingest two hubs with colliding IDs and unrelated accounts. Test unmapped reports, deliberate match, stale binding, and untrusted redirect rejection.
- **`credit_redemption_race_and_timeout` (AC5).** Race direct and hub credit attempts, drop upstream reply after spend, then assert durable pending or confirmed receipt and one external redemption.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Window data and scopes | 1 | `usage_contract_and_scope_matrix` |
| 2 — Freshness and sparse updates | 2 | `observation_merge_and_generation` |
| 3 — Non-intrusive poll scheduler | 3 | `poll_backoff_and_reset_clock` |
| 4 — cliproxy ingestion and attribution | 4 | `hub_origin_and_mapping_fixture` |
| 5 — Explicit and durable reset redemption | 5 | `credit_redemption_race_and_timeout` |

## Dependencies & Sequencing

- [D3-1](../story-D3-1/D3-1-multi-account-provider-instance-registry-and-isolation.md) — Credential generation and source ownership
- [D3-2](../story-D3-2/D3-2-subscription-cli-and-acp-driver-adapters.md) — Quiet probe and quota-limit interfaces
- [D2-2](../../epic-D2/story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Idempotent observations, projection persistence and receipts

Implement schemas and reducer first. Plug in quiet adapter/hub observation sources, then implement credit redemption and recovery.

## Risks & Mitigations

- Incorrect account matching can block or spend another subscription. Require explicit hub mapping, generation and driver compatibility checks, and provenance in reports.
- Upstream timeout can hide a successful redemption. Keep unresolved attempts pending reconciliation and refresh receipts using vendor-supported status or idempotency.
