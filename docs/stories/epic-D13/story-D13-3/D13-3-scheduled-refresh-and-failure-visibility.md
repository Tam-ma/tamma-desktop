# Story D13-3: Scheduled Catalog Refresh & Discovery Failure Visibility

**Status:** drafted  
**Priority:** P0  
**PR:** PR A — Discovery  
**Architecture:** [MODEL-ROUTING.md §3.4 & §8.2](../../../architecture/MODEL-ROUTING.md#34-engineering-defaults-schedule-ttl-and-backoff)

## User Story

As a **user running Tamma Desktop continuously**,  
I want model catalogs to refresh automatically on add, login, startup, and on a consistent background schedule — with loud failure visibility,  
So that catalogs stay fresh and broken accounts are surfaced immediately.

## Scope

- **Unified due check (`crates/tamma-providers/src/hub.rs`):**
  - Share one `catalog_refresh_due(inst, now)` rule across startup `refresh_stale_catalogs()` (`hub.rs:10674`, updated from 24h) and new `refresh_due_catalogs()`:
    - Healthy live catalog (`discovery_error.is_none()`): due after **6 hours** (`CATALOG_TTL_MS = 21_600_000`).
    - Failed catalog (`discovery_error.is_some()`): due after failure backoff (**5m** → **15m** → **60m** based on `consecutive_discovery_failures`; resets to `0` on recovery).
    - Never attempted / empty: due immediately.
  - Serialize per account via existing `catalog_locks`; skip disabled and removed accounts.
- **Daemon background scheduler (`crates/tammad/src/daemon.rs`):**
  - Keep startup `refresh_stale_catalogs()` and add a cancellable Tokio loop waking every **5 minutes** (matching the 5-minute shortest retry backoff) to run `hub.refresh_due_catalogs()` on a blocking thread.
- **Bulk refresh RPC:**
  - Add `provider.accounts.models.refresh_all` in `crates/tammad/src/ipc/providers.rs`, the production `DaemonOp` enum and `plan()` dispatch in `apps/desktop/src-tauri/src/daemon_ops.rs` (lines 254 & 2341), TypeScript `apps/desktop/src/lib/ipc/daemon-ops.ts`, and test cases in `apps/desktop/src-tauri/src/daemon_op_cases.rs`.
- **Loud failure events (`crates/tamma-providers/src/events.rs`):**
  - Add `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED` emitted whenever discovery fails or returns empty.
  - Enrich `PROVIDER.ACCOUNT.MODELS_REFRESHED` with `catalogSource`, `verifiedModelCount`, `canonicalModelCount`, `discoveryError`, and `discoveryFailureKind`.
- **Desktop account status surface:**
  - Display `catalog_source` badge (`Live`, `Built-in`, `Stale`, `Unsupported`, `Failed`) and plain-English `discovery_error` on account cards (`ProviderInstanceCard.svelte` / `ProviderModelsSection.svelte`).

## Acceptance Criteria

1. **D13-3.AC1 · Refresh on add and login.** Adding an account or completing sign-in triggers non-blocking discovery and emits `PROVIDER.ACCOUNT.MODELS_REFRESHED` (and `MODELS_DISCOVERY_FAILED` on failure).
2. **D13-3.AC2 · Consistent 6h healthy TTL and 5m/15m/60m failure backoff.** Healthy live accounts do not re-probe before 6 hours on startup or schedule; failed accounts become due at 5m, 15m, and 60m intervals (tested deterministically with `ManualClock`).
3. **D13-3.AC3 · Scheduler alignment & clean shutdown.** The daemon scheduler wakes every 5 minutes (so 5-minute retries fire on time) and stops cleanly when daemon shutdown cancels its token.
4. **D13-3.AC4 · Loud failure events.** Failing or empty discovery emits `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED` with sanitized `failureKind`, `reason`, `retainedCachedCount`, and `consecutiveFailures`.
5. **D13-3.AC5 · Bulk refresh RPC.** `provider.accounts.models.refresh_all` refreshes all enabled accounts and returns per-account summaries.

## Tests

- Rust tests in `crates/tamma-providers/tests/account_models.rs`:
  - Update `add_discovers_and_startup_refreshes_only_empty_or_stale_catalogs` (lines 35–58, which currently holds a failed discovery unrefreshed for 24h) into two explicit checks:
    1. A **failed** (`AuthExpired`) discovery does not retry before 5m, retries at 5m, then 15m, then 60m, and resets to `0` on recovery.
    2. A **healthy** live discovery is not re-probed before 6h (`21_599_999` ms) and refreshes at 6h (`21_600_001` ms).
  - `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED` emitted on failure and empty catalog, with zero secret/path leakage.
  - Concurrent add + manual refresh serialized via `catalog_locks`.
- Daemon test in `crates/tammad/tests/provider_turns.rs` covering `provider.accounts.models.refresh_all` and scheduler cancellation.
- Vitest test verifying `Live` / `Built-in` / `Stale` / `Unsupported` / `Failed` badges and `discovery_error` rendering.
