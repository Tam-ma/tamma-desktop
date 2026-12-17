# Story D13-3: Scheduled Catalog Refresh & Discovery Failure Visibility

**Status:** drafted  
**Priority:** P0  
**PR:** PR A — Discovery  
**Architecture:** [MODEL-ROUTING.md §3.4 & §8.2](../../../architecture/MODEL-ROUTING.md#34-schedule-ttl-and-backoff-consistent-cadence)

## User Story

As a **user running Tamma Desktop continuously**,  
I want model catalogs to refresh automatically on add, login, startup, and on a consistent background schedule — with loud failure visibility,  
So that catalogs stay fresh and broken accounts are surfaced immediately.

## Scope

- **Unified TTL & due-refresh logic (`crates/tamma-providers/src/hub.rs`):**
  - Unify `CATALOG_TTL_MS = 6 * 60 * 60 * 1000` (6 hours) across both startup `refresh_stale_catalogs()` (updating `hub.rs:10686` from 24h) and new `refresh_due_catalogs()`.
  - Retry failed accounts using `consecutive_discovery_failures` backoff: `5m → 15m → 60m` (capped at `60m`; resets to `0` on success).
  - Serialize per account via existing `catalog_locks`; skip disabled and removed accounts.
- **Daemon background scheduler (`crates/tammad/src/daemon.rs`):**
  - Keep startup `refresh_stale_catalogs()` and add a cancellable Tokio background loop waking every **5 minutes** (matching the shortest 5m retry backoff) to run `hub.refresh_due_catalogs()` on a blocking thread.
- **Bulk refresh RPC:**
  - Add `provider.accounts.models.refresh_all` in `crates/tammad/src/ipc/providers.rs`, `apps/desktop/src-tauri/src/daemon_op_cases.rs`, and `apps/desktop/src/lib/ipc/daemon-ops.ts`.
- **Loud failure events (`crates/tamma-providers/src/events.rs`):**
  - Add `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED` emitted whenever discovery fails or returns empty.
  - Enrich `PROVIDER.ACCOUNT.MODELS_REFRESHED` with `catalogSource`, `verifiedModelCount`, `canonicalModelCount`, `discoveryError`, and `discoveryFailureKind`.
- **Desktop account status surface:**
  - Display `catalog_source` badge (`Live`, `Built-in`, `Stale`, `Unsupported`, `Failed`) and plain-English `discovery_error` on account cards (`ProviderInstanceCard.svelte` / `ProviderModelsSection.svelte`).

## Acceptance Criteria

1. **D13-3.AC1 · Refresh on add and login.** Adding an account or completing sign-in triggers non-blocking discovery and emits `PROVIDER.ACCOUNT.MODELS_REFRESHED` (and `MODELS_DISCOVERY_FAILED` on failure).
2. **D13-3.AC2 · Consistent 6h TTL and 5m/15m/60m backoff.** Healthy accounts do not re-probe before 6 hours on startup or schedule; failed accounts become due at 5m, 15m, and 60m intervals (tested deterministically with `ManualClock`).
3. **D13-3.AC3 · Scheduler alignment & clean shutdown.** The daemon scheduler wakes every 5 minutes (so 5-minute retries fire on time) and stops cleanly when daemon shutdown cancels its token.
4. **D13-3.AC4 · Loud failure events.** Failing or empty discovery emits `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED` with sanitized `failureKind`, `reason`, `retainedCachedCount`, and `consecutiveFailures`.
5. **D13-3.AC5 · Bulk refresh RPC.** `provider.accounts.models.refresh_all` refreshes all enabled accounts and returns per-account summaries.

## Tests

- Rust tests in `crates/tamma-providers/tests/account_models.rs` (updating line 56 TTL assertion from 24h to 6h):
  - 6h TTL respected for healthy accounts; stale accounts refresh on due pass.
  - Backoff progression `5m → 15m → 60m → 60m` and reset to `0` on recovery.
  - `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED` emitted on failure and empty catalog, with zero secret/path leakage.
  - Concurrent add + manual refresh serialized via `catalog_locks`.
- Daemon test in `crates/tammad/tests/provider_turns.rs` covering `provider.accounts.models.refresh_all` and scheduler cancellation.
- Vitest test verifying `Live` / `Built-in` / `Stale` / `Unsupported` / `Failed` badges and `discovery_error` rendering.
