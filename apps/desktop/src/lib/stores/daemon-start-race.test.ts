/**
 * Start and Retry under overlap: a superseded start never wins or leaves a
 * second subscription behind, and there is one retry result for every surface.
 */
import { describe, expect, it } from "vitest";
import { StartTransport } from "../../test/fixtures/start-transport";
import { DaemonStore } from "./daemon.svelte";

const FAIL = { ok: false as const, code: "START.TIMEOUT", reason: "timed out" };
const FAIL_REFUSED = { ok: false as const, code: "START.REFUSED", reason: "refused" };

describe("start epoch", () => {
  it("a start superseded while connecting drops its transport; the newer one wins", async () => {
    const store = new DaemonStore();
    const a = new StartTransport([FAIL]);
    const b = new StartTransport([{ ok: true }]);
    a.hold();
    const first = store.start(a);
    await store.reconnect(b);
    expect(store.isLive).toBe(true);
    a.release();
    await first;
    // A's late failure wrote nothing, and A was closed and never subscribed.
    expect(store.isLive).toBe(true);
    expect(store.state.live?.state).toBe("connected");
    expect(store.connection.errorCode ?? null).toBeNull();
    expect(a.subscribes).toBe(0);
    expect(a.closes).toBeGreaterThan(0);
    expect(b.liveSubscriptions).toBe(1);
    expect(store.subscriptionCount).toBe(1);
  });

  it("a start superseded while subscribing undoes its subscription", async () => {
    const store = new DaemonStore();
    const a = new StartTransport([{ ok: true }]);
    const b = new StartTransport([FAIL_REFUSED]);
    a.holdSubscribe();
    const first = store.start(a);
    await Promise.resolve();
    await Promise.resolve();
    await store.reconnect(b);
    a.releaseSubscribe();
    await first;
    expect(a.subscribes).toBe(1);
    expect(a.liveSubscriptions).toBe(0);
    expect(b.liveSubscriptions).toBe(1);
    expect(store.subscriptionCount).toBe(1);
    // B's failure is what shows, not A's late success.
    expect(store.state.live?.code).toBe("START.REFUSED");
    expect(store.isLive).toBe(false);
  });

  it("stop() during a start leaves nothing subscribed", async () => {
    const store = new DaemonStore();
    const a = new StartTransport([{ ok: true }]);
    a.hold();
    const first = store.start(a);
    store.stop();
    a.release();
    await first;
    expect(a.liveSubscriptions).toBe(0);
    expect(store.subscriptionCount).toBe(0);
    expect(store.connection.phase).toBe("idle");
  });
});

describe("one retry result", () => {
  it("a press while a retry runs is busy and changes nothing", async () => {
    const store = new DaemonStore();
    const t = new StartTransport([FAIL, FAIL_REFUSED]);
    await store.start(t);
    t.hold();
    const running = store.retryConnection(t);
    expect(store.retry?.phase).toBe("running");
    expect(await store.retryConnection(t)).toBe("busy");
    expect(store.retry?.phase).toBe("running");
    t.release();
    expect(await running).toBe("failed");
    expect(store.retry).toMatchObject({ phase: "failed", code: "START.REFUSED" });
    expect(t.connects).toBe(2);
  });

  it("stop() and a restart clear the result; a stop mid-retry is not written back", async () => {
    const store = new DaemonStore();
    const t = new StartTransport([FAIL]);
    await store.start(t);
    await store.retryConnection(t);
    expect(store.retry?.phase).toBe("failed");
    store.stop();
    expect(store.retry).toBeNull();

    await store.start(t);
    await store.retryConnection(t);
    expect(store.retry?.phase).toBe("failed");
    void store.restartOwnedDaemon();
    expect(store.retry).toBeNull();

    t.hold();
    const running = store.retryConnection(t);
    store.stop();
    expect(store.retry).toBeNull();
    t.release();
    await running;
    expect(store.retry).toBeNull();
  });

  it("a connection event clears a result it contradicts, never a running retry", async () => {
    const store = new DaemonStore();
    const t = new StartTransport([FAIL]);
    await store.start(t);
    await store.retryConnection(t);
    expect(store.retry?.phase).toBe("failed");
    // Still disconnected: the failure stands.
    t.sink?.({ kind: "tammad.connection", state: "disconnected", code: "START.REFUSED" });
    store.flushNow();
    expect(store.retry?.phase).toBe("failed");
    // Connected again: the failure is stale.
    t.sink?.({ kind: "tammad.connection", state: "connected" });
    store.flushNow();
    expect(store.retry).toBeNull();

    const ok = new StartTransport([{ ok: true }]);
    expect(await store.retryConnection(ok)).toBe("connected");
    ok.sink?.({ kind: "tammad.connection", state: "disconnected", code: "START.CONNECTION_LOST" });
    store.flushNow();
    expect(store.retry).toBeNull();

    ok.hold();
    const running = store.retryConnection(ok);
    ok.sink?.({ kind: "tammad.connection", state: "connected" });
    store.flushNow();
    expect(store.retry?.phase).toBe("running");
    ok.release();
    await running;
  });
});
