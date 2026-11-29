/**
 * The sync layer owns the wire; screens only read the cache store. A sync is
 * cursor-resumed (`after_seq` + store identity); the host answers with ≤ 128
 * deltas or an authoritative snapshot. Push wakes, pull-to-refresh ("sync
 * now") and reconnects all funnel through `syncNow`.
 */

import type { Store } from "../core/store";
import type { MobileCache, SyncResponse } from "../contracts/model";
import { reconcile } from "./reconcile";

export interface SyncChannel {
  fetch(request: { readonly afterSeq: number | null; readonly storeId: string | null; readonly forceSnapshot: boolean }): Promise<SyncResponse>;
}

export type SyncReason = "launch" | "wake" | "reconnect" | "pull-to-refresh" | "foreground";

export type SyncResult =
  | { readonly ok: true; readonly applied: number; readonly syncedAt: number }
  | { readonly ok: false; readonly reason: string };

export class SyncClient {
  readonly #store: Store<MobileCache>;
  readonly #channel: () => SyncChannel | null;
  readonly #now: () => number;
  #inflight: Promise<SyncResult> | null = null;

  constructor(store: Store<MobileCache>, channel: () => SyncChannel | null, now: () => number) {
    this.#store = store;
    this.#channel = channel;
    this.#now = now;
  }

  syncNow(reason: SyncReason): Promise<SyncResult> {
    if (this.#inflight) return this.#inflight;
    const run = this.#run(reason).finally(() => {
      this.#inflight = null;
    });
    this.#inflight = run;
    return run;
  }

  async #run(_reason: SyncReason): Promise<SyncResult> {
    const channel = this.#channel();
    if (!channel) return { ok: false, reason: "offline" };
    try {
      const cursor = this.#store.get().cursor;
      let response = await channel.fetch({ afterSeq: cursor?.seq ?? null, storeId: cursor?.storeId ?? null, forceSnapshot: false });
      let result = reconcile(this.#store.get(), response, this.#now());
      if (!result.ok) {
        response = await channel.fetch({ afterSeq: null, storeId: null, forceSnapshot: true });
        result = reconcile(this.#store.get(), response, this.#now());
        if (!result.ok) return { ok: false, reason: result.reason };
      }
      this.#store.set(result.cache);
      return { ok: true, applied: result.applied, syncedAt: result.cache.syncedAt ?? this.#now() };
    } catch (error) {
      return { ok: false, reason: error instanceof Error ? error.message : "sync failed" };
    }
  }
}
