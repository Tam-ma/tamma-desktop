/**
 * Cache reconciliation (D7-4 D1, MOBILE-REMOTE §4): apply a decrypted sync
 * response to the local cache.
 *
 * - Deltas at or below the cursor are ignored (replays are harmless).
 * - Rows are upserted by stable id, preserving list position, so a re-render
 *   swaps content without losing scroll position.
 * - Decision rows never move backwards in revision (CAS truth).
 * - A store identity change invalidates the cursor: only a snapshot applies.
 */

import type { MobileCache, ProjectionDelta, SyncResponse } from "../contracts/model";

export type ReconcileResult =
  | { readonly ok: true; readonly cache: MobileCache; readonly applied: number }
  | { readonly ok: false; readonly reason: "snapshot-required" };

function upsert<T>(rows: readonly T[], row: T, idOf: (r: T) => string, accept: (prev: T, next: T) => boolean = () => true): readonly T[] {
  const id = idOf(row);
  const index = rows.findIndex((r) => idOf(r) === id);
  if (index === -1) return [...rows, row];
  if (!accept(rows[index] as T, row)) return rows;
  const next = rows.slice();
  next[index] = row;
  return next;
}

function applyDelta(cache: MobileCache, delta: ProjectionDelta): MobileCache {
  switch (delta.kind) {
    case "decision.upsert":
      return { ...cache, decisions: upsert(cache.decisions, delta.decision, (d) => d.id, (prev, next) => next.revision >= prev.revision) };
    case "thread.upsert":
      return { ...cache, threads: upsert(cache.threads, delta.thread, (t) => t.id) };
    case "workflow.upsert":
      return { ...cache, workflows: upsert(cache.workflows, delta.workflow, (w) => w.id) };
    case "diff.upsert":
      return { ...cache, diffs: upsert(cache.diffs, delta.diff, (d) => `${d.workflowId}/${d.turnId}`) };
    case "account.upsert":
      return { ...cache, accounts: upsert(cache.accounts, delta.account, (a) => a.id) };
    case "failover.upsert":
      return { ...cache, failovers: upsert(cache.failovers, delta.failover, (f) => f.id) };
    case "quota.recovered":
      return {
        ...cache,
        accounts: cache.accounts.map((a) => (a.id === delta.providerInstanceId ? { ...a, recoveredAt: delta.recoveredAt } : a)),
      };
    case "budget.set":
      return { ...cache, budget: delta.budget };
    case "device.upsert":
      return { ...cache, devices: upsert(cache.devices, delta.device, (d) => d.id) };
    case "policy.changed":
      return { ...cache, autonomy: { ...cache.autonomy, value: delta.value } };
  }
}

export function reconcile(cache: MobileCache, response: SyncResponse, nowMs: number): ReconcileResult {
  if (response.mode === "snapshot") {
    return {
      ok: true,
      applied: 1,
      cache: { ...response.snapshot, cursor: { storeId: response.storeId, seq: response.highWater }, syncedAt: nowMs },
    };
  }
  if (cache.cursor !== null && cache.cursor.storeId !== response.storeId) return { ok: false, reason: "snapshot-required" };
  if (cache.cursor === null) return { ok: false, reason: "snapshot-required" };
  const after = cache.cursor.seq;
  let next = cache;
  let applied = 0;
  for (const delta of [...response.events].sort((a, b) => a.seq - b.seq)) {
    if (delta.seq <= after) continue;
    next = applyDelta(next, delta);
    applied += 1;
  }
  return {
    ok: true,
    applied,
    cache: { ...next, cursor: { storeId: response.storeId, seq: Math.max(after, response.highWater) }, syncedAt: nowMs },
  };
}
