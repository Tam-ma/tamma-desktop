# Story D13-3: Scheduled Catalog Refresh & Discovery Failure Visibility

**Status:** drafted  
**Priority:** P0  
**PR:** PR A — Discovery  
**Architecture:** [MODEL-ROUTING.md §3.3 & §8.2](../../../architecture/MODEL-ROUTING.md#33-when-discovery-runs)

## User Story

As a **user running Tamma Desktop all day**,  
I want model catalogs to stay fresh automatically on add, login, startup, and on a background schedule, and I want loud visibility whenever discovery fails,  
So that new models appear without manual work and broken accounts never hide behind an empty list.

## Scope

- **`ProviderHub::refresh_due_catalogs`** (`crates/tamma-providers/src/hub.rs`):
  - Refreshes enabled accounts whose live catalog is older than 6 hours (`CATALOG_TTL_MS`), or that have never succeeded, or whose prior failure backoff has elapsed (`5m → 15m → 60m` based on `consecutive_discovery_failures`).
  - Serializes per account via existing `catalog_locks`; skips disabled/removed accounts.
- **Daemon background scheduler** (`crates/tammad/src/daemon.rs`):
  - Keep startup `refresh_stale_catalogs()` and add a cancellable Tokio background task waking every 15 minutes to run `refresh_due_catalogs()` on a blocking thread.
- **Manual bulk refresh RPC:**
  - Add `provider.accounts.models.refresh_all` in `crates/tammad/src/ipc/providers.rs` and `apps/desktop/src-tauri/src/daemon_op_cases.rs` / `apps/desktop/src/lib/ipc/daemon-ops.ts`.
- **Loud failure events (`crates/tamma-providers/src/events.rs`):**
  - Add `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED` emitted whenever discovery fails or returns empty.
  - Enrich `PROVIDER.ACCOUNT.MODELS_REFRESHED` with `catalogSource`, `canonicalModelCount`, `discoveryError`, and `discoveryFailureKind`.
- **Desktop account status surface:**
  - Show `catalog_source` badge (`Live`, `Built-in`, `Stale`, `Failed`) and plain-English `discovery_error` on account cards (`ProviderInstanceCard.svelte` / `ProviderModelsSection.svelte`) without waiting for PR B.

## Acceptance Criteria

1. **D13-3.AC1 · Refresh on add and login.** Adding an account or completing sign-in triggers non-blocking discovery and emits `PROVIDER.ACCOUNT.MODELS_REFRESHED` (or `MODELS_DISCOVERY_FAILED` on error).
2. **D13-3.AC2 · Scheduled refresh with TTL and backoff.** Healthy accounts are not re-probed before 6 hours; failed accounts retry at 5m, 15m, and 60m intervals using `Clock` (deterministically testable with `ManualClock`).
3. **D13-3.AC3 · Clean daemon shutdown.** Cancelling the daemon shutdown token stops the background scheduler promptly without leaking tasks.
4. **D13-3.AC4 · Loud failure events.** A failing or empty discovery emits `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED` with sanitized `failureKind`, `reason`, `retainedCachedCount`, and `consecutiveFailures`.
5. **D13-3.AC5 · Bulk refresh RPC.** Calling `provider.accounts.models.refresh_all` refreshes all enabled accounts and returns per-account success/failure summaries.

## Tests

- Rust tests in `crates/tamma-providers/tests/account_models.rs` using `ManualClock` and `ScriptedFactory`:
  - 6h healthy TTL respected; stale accounts refresh on due pass.
  - Failure backoff progression (`5m → 15m → 60m → 60m`) and reset to `0` on recovery.
  - `PROVIDER.ACCOUNT.MODELS_DISCOVERY_FAILED` emitted on error and empty list, with zero secret/path leakage.
  - Concurrent add + manual refresh serialized cleanly via `catalog_locks`.
- Daemon integration test in `crates/tammad/tests/provider_turns.rs` covering `provider.accounts.models.refresh_all` and scheduler lifecycle.
- Vitest test for catalog status badge (`Live`, `Built-in`, `Stale`, `Failed`) and error display in Desktop settings.
