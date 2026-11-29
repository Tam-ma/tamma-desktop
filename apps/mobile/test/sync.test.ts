import { describe, expect, it } from "vitest";

import { demoProjections } from "../src/app/fixtures";
import { EMPTY_CACHE, type MobileCache, type SyncResponse } from "../src/contracts/model";
import { createStore } from "../src/core/store";
import { reconcile } from "../src/sync/reconcile";
import { SyncClient, type SyncChannel } from "../src/sync/syncClient";
import { T0 } from "./support/doubles";

const projections = demoProjections(T0);
const synced = (seq: number, storeId = "store-a"): MobileCache => ({ ...projections, cursor: { storeId, seq }, syncedAt: T0 - 1 });
const review = projections.decisions.find((d) => d.id === "dec-review-r44")!;

describe("reconcile", () => {
  it("a snapshot replaces the cache and sets the cursor to the high-water mark", () => {
    const result = reconcile(EMPTY_CACHE, { storeId: "store-a", mode: "snapshot", snapshot: projections, highWater: 42 }, T0);
    expect(result).toMatchObject({ ok: true, applied: 1, cache: { cursor: { storeId: "store-a", seq: 42 }, syncedAt: T0 } });
    if (result.ok) expect(result.cache.decisions).toHaveLength(3);
  });

  it("a delta without a cursor, or from a different store identity, requires a snapshot", () => {
    const delta: SyncResponse = { storeId: "store-a", mode: "delta", events: [], highWater: 3 };
    expect(reconcile(EMPTY_CACHE, delta, T0)).toEqual({ ok: false, reason: "snapshot-required" });
    expect(reconcile(synced(3, "store-old"), delta, T0)).toEqual({ ok: false, reason: "snapshot-required" });
  });

  it("ignores replayed deltas at or below the cursor and applies the rest in seq order", () => {
    const result = reconcile(
      synced(10),
      {
        storeId: "store-a",
        mode: "delta",
        highWater: 12,
        events: [
          { kind: "policy.changed", seq: 12, value: 90 },
          { kind: "policy.changed", seq: 9, value: 70 }, // replay: ignored
          { kind: "policy.changed", seq: 11, value: 75 },
        ],
      },
      T0,
    );
    expect(result).toMatchObject({ ok: true, applied: 2, cache: { cursor: { seq: 12 }, autonomy: { value: 90 } } });
  });

  it("decision rows never move backwards in revision (CAS truth)", () => {
    const stale = { ...review, revision: review.revision - 1, title: "stale" };
    const fresh = { ...review, revision: review.revision + 1, status: "resolved" as const };
    const result = reconcile(
      synced(0),
      { storeId: "store-a", mode: "delta", highWater: 2, events: [{ kind: "decision.upsert", seq: 1, decision: fresh }, { kind: "decision.upsert", seq: 2, decision: stale }] },
      T0,
    );
    expect(result.ok && result.cache.decisions.find((d) => d.id === review.id)).toMatchObject({ revision: review.revision + 1, status: "resolved" });
  });

  it("upserts by stable id: existing rows keep their position, new rows append", () => {
    const before = synced(0);
    const updatedWf = { ...before.workflows[0]!, progressPercent: 99 };
    const newWf = { ...before.workflows[0]!, id: "wf-new" };
    const result = reconcile(
      before,
      { storeId: "store-a", mode: "delta", highWater: 2, events: [{ kind: "workflow.upsert", seq: 1, workflow: updatedWf }, { kind: "workflow.upsert", seq: 2, workflow: newWf }] },
      T0,
    );
    if (!result.ok) throw new Error("expected ok");
    expect(result.cache.workflows.map((w) => w.id)).toEqual([...before.workflows.map((w) => w.id), "wf-new"]);
    expect(result.cache.workflows[0]!.progressPercent).toBe(99);
  });

  it("folds PROVIDER.QUOTA.RECOVERED into the account row", () => {
    const result = reconcile(synced(0), { storeId: "store-a", mode: "delta", highWater: 1, events: [{ kind: "quota.recovered", seq: 1, providerInstanceId: "acct-claude-work", recoveredAt: T0 }] }, T0);
    expect(result.ok && result.cache.accounts.find((a) => a.id === "acct-claude-work")!.recoveredAt).toBe(T0);
  });
});

describe("SyncClient", () => {
  function client(responses: (req: Parameters<SyncChannel["fetch"]>[0]) => SyncResponse | Promise<SyncResponse>, initial: MobileCache = synced(5)) {
    const store = createStore<MobileCache>(initial);
    const requests: Parameters<SyncChannel["fetch"]>[0][] = [];
    let online = true;
    const channel: SyncChannel = { fetch: async (req) => (requests.push(req), responses(req)) };
    const sync = new SyncClient(store, () => (online ? channel : null), () => T0);
    return { store, sync, requests, setOnline: (v: boolean) => (online = v) };
  }

  it("resumes from the cursor (after_seq + store identity)", async () => {
    const c = client(() => ({ storeId: "store-a", mode: "delta", events: [{ kind: "policy.changed", seq: 6, value: 88 }], highWater: 6 }));
    expect(await c.sync.syncNow("pull-to-refresh")).toEqual({ ok: true, applied: 1, syncedAt: T0 });
    expect(c.requests).toEqual([{ afterSeq: 5, storeId: "store-a", forceSnapshot: false }]);
    expect(c.store.get().autonomy.value).toBe(88);
  });

  it("a store identity change refetches an authoritative snapshot", async () => {
    const c = client((req) =>
      req.forceSnapshot
        ? { storeId: "store-b", mode: "snapshot", snapshot: { ...projections, decisions: [] }, highWater: 1 }
        : { storeId: "store-b", mode: "delta", events: [], highWater: 1 },
    );
    expect(await c.sync.syncNow("reconnect")).toMatchObject({ ok: true });
    expect(c.requests.map((r) => r.forceSnapshot)).toEqual([false, true]);
    expect(c.store.get()).toMatchObject({ cursor: { storeId: "store-b", seq: 1 }, decisions: [] });
  });

  it("is single-flight: concurrent wakes share one fetch", async () => {
    let release!: () => void;
    const gate = new Promise<void>((r) => (release = r));
    const c = client(async () => (await gate, { storeId: "store-a", mode: "delta", events: [], highWater: 5 }));
    const a = c.sync.syncNow("wake");
    const b = c.sync.syncNow("foreground");
    release();
    expect(await a).toEqual(await b);
    expect(c.requests).toHaveLength(1);
  });

  it("offline or a failing channel reports honestly and leaves the cache untouched", async () => {
    const c = client(() => {
      throw new Error("workstation unreachable");
    });
    const before = c.store.get();
    expect(await c.sync.syncNow("wake")).toEqual({ ok: false, reason: "workstation unreachable" });
    c.setOnline(false);
    expect(await c.sync.syncNow("wake")).toEqual({ ok: false, reason: "offline" });
    expect(c.store.get()).toBe(before);
  });
});
