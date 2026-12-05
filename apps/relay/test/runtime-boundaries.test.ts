import { afterEach, expect, it, vi } from "vitest";
import { defaultDeps } from "@tamma/saqr-relay/host-do";
import { RelayStore } from "@tamma/saqr-relay/storage";
import { FakeDurableObjectState, RelayHarness } from "./harness/runtime.js";

afterEach(() => vi.unstubAllGlobals());

it("creates the runtime keepalive and upgrades the client half of the pair", () => {
  const deps = defaultDeps(new RelayHarness().env);
  vi.useFakeTimers();
  try {
    vi.setSystemTime(1234);
    expect(deps.now()).toBe(1234);
  } finally { vi.useRealTimers(); }
  expect(deps.autoResponsePair?.()).toBeNull();
  expect(deps.upgrade).toThrow("WebSocketPair is not available");
  const pair = [{ side: "client" }, { side: "server" }];
  vi.stubGlobal("WebSocketRequestResponsePair", class { constructor(readonly ping: string, readonly pong: string) {} });
  vi.stubGlobal("WebSocketPair", class { 0 = pair[0]; 1 = pair[1]; });
  vi.stubGlobal("Response", class { constructor(_body: null, init: object) { Object.assign(this, init); } });
  expect(deps.autoResponsePair?.()).toMatchObject({ ping: "ping", pong: "pong" });
  const upgrade = deps.upgrade();
  expect(upgrade.server).toBe(pair[1]);
  expect(upgrade.response()).toMatchObject({ status: 101, webSocket: pair[0] });
});

it("loads usable persisted counters after a restart and discards malformed values", () => {
  const { sql } = new FakeDurableObjectState();
  const store = new RelayStore(sql);
  store.migrate();
  for (const [raw, expected] of [
    ["{", {}], ["null", {}], ['{"frames":7,"oldField":"retired"}', { frames: 7 }],
  ] as const) {
    store.setMeta("counters", raw);
    expect(new RelayStore(sql).loadCounters()).toEqual(expected);
  }
});

it("evicts the oldest rate bucket without replenishing the retained bucket", async () => {
  const { BucketRegistry } = await import("@tamma/saqr-relay/rate-limit");
  const spec = { burst: 1, ratePerSec: 1 };
  const registry = new BucketRegistry(2);
  const take = (key: string) => registry.takeAll([{ key, spec, amount: 1 }], 0);
  for (const key of ["one", "two", "three"]) expect(take(key)).toEqual({ ok: true });
  expect(take("two")).toEqual({ ok: false, retryAfterMs: 1000 });
  expect(take("one")).toEqual({ ok: true });
  expect(registry.size).toBe(2);
});

it("returns the default HTTP status for frame errors without a dedicated status", async () => {
  const { errorResponse } = await import("@tamma/saqr-relay/http");
  const response = errorResponse("FRAME_TYPE_NOT_ALLOWED");
  expect(response.status).toBe(400);
  expect((await response.json()).error.code).toBe("FRAME_TYPE_NOT_ALLOWED");
});

// BUG: a zero-capacity registry retains the first bucket, exceeding its configured bound.
it.fails("never retains an entry beyond a zero bucket limit", async () => {
  const { BucketRegistry } = await import("@tamma/saqr-relay/rate-limit");
  let registry: InstanceType<typeof BucketRegistry>;
  try {
    registry = new BucketRegistry(0);
    registry.get("one", { burst: 1, ratePerSec: 1 }, 0);
  } catch (error) {
    if (error instanceof RangeError) return;
    throw error;
  }
  expect(registry.size).toBe(0);
});
