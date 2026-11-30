import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { defaultServerProfile } from "@tamma/document-contracts";
import type { ConnectionInfo, EventSink, Transport } from "../ipc/transport";
import { demoSnapshot } from "../../test/fixtures/demo-data";
import type { CommandName } from "../ipc/types";
import { DaemonStore } from "./daemon.svelte";
import { FRAME_MS } from "./batcher";

class FakeTransport implements Transport {
  readonly name = "fake";
  sink: EventSink | null = null;
  subscribeCalls = 0;
  unsubscribed = 0;
  requests: CommandName[] = [];

  async connect(): Promise<ConnectionInfo> {
    const p = defaultServerProfile({ capabilities: ["event.subscribe"] });
    return {
      source: "tammad",
      native: false,
      note: "fake",
      daemonStatus: null,
      handshake: {
        outcome: "accepted",
        protocol: p.protocol,
        contracts: p.contracts,
        encoding: "json",
        maxFrameBytes: p.maxFrameBytes,
        capabilities: ["event.subscribe"],
        daemon: { version: "9.9.9", instanceId: "fake" },
      },
    };
  }
  async subscribe(sink: EventSink) {
    this.subscribeCalls += 1;
    this.sink = sink;
    return () => {
      this.unsubscribed += 1;
      this.sink = null;
    };
  }
  async request(command: CommandName): Promise<never> {
    this.requests.push(command);
    return { commandId: "c1", state: "committed" } as never;
  }
  close(): void {}
}

describe("DaemonStore (singleton multiplexed IPC store)", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("shows the dial returned by policy readback, including a concurrent update", async () => {
    const store = new DaemonStore();
    const rpc = vi.spyOn(store, "call").mockResolvedValueOnce({value: 84}).mockResolvedValueOnce({value: 86});
    expect(await store.setAutonomy(84, "welcome")).toBe(86);
    expect(store.state.autonomy).toBe(86);
    expect(rpc.mock.calls).toEqual([[{op:"governance_dial_set", value:84, surface:"welcome"}], [{op:"governance_dial_get"}]]);
  });

  it("rejects a daemon validation error before writing settings", async () => {
    const store = new DaemonStore();
    const rpc = vi.spyOn(store, "call").mockResolvedValue({
      valid:false, diagnostics:[{severity:"error", path:"config.studio.switching.failoverAtPct", message:"invalid threshold"}],
    });
    await expect(store.applyConfig(store.state.config, 0, "[switching]\nfailover_at_pct = 90")).rejects.toThrow("L2");
    expect(rpc).toHaveBeenCalledTimes(1);
  });

  it("opens exactly one subscription even when started repeatedly", async () => {
    const store = new DaemonStore();
    const t = new FakeTransport();
    await Promise.all([store.start(t), store.start(t), store.start(t)]);
    expect(t.subscribeCalls).toBe(1);
    expect(store.subscriptionCount).toBe(1);
    expect(store.connection).toMatchObject({ phase: "connected", daemonVersion: "9.9.9" });
    store.stop();
    expect(t.unsubscribed).toBe(1);
    expect(store.subscriptionCount).toBe(0);
  });

  it("batches a burst of events into one reactive apply per frame", async () => {
    const store = new DaemonStore();
    const t = new FakeTransport();
    await store.start(t);
    t.sink?.({ kind: "snapshot", snapshot: demoSnapshot(0) });
    for (let i = 0; i < 50; i++) {
      t.sink?.({ kind: "subthread.line", subThreadId: "st-astra", line: { id: `x${i}`, who: "agent", text: "", at: 0 } });
    }
    expect(store.state.applied).toBe(0); // nothing applied until the frame closes
    vi.advanceTimersByTime(FRAME_MS);
    expect(store.state.applied).toBe(51);
    expect(store.batchStats.batches).toBe(1);
    store.stop();
  });

  it("derives the dock's active vs Done sub-threads for the selected project", async () => {
    const store = new DaemonStore();
    const t = new FakeTransport();
    await store.start(t);
    t.sink?.({ kind: "snapshot", snapshot: demoSnapshot(0) });
    store.flushNow();
    expect(store.activeSubThreads.map((s) => s.agent)).toEqual(["astra", "kimi", "claude"]);
    expect(store.doneSubThreads).toHaveLength(2);
    expect(store.completedProjects.map((p) => p.id)).toEqual(["tamma-cli-v1"]);
    store.stop();
  });

  it("forwards effects to listeners after each batch", async () => {
    const store = new DaemonStore();
    const t = new FakeTransport();
    const seen = vi.fn();
    store.onEffect(seen);
    await store.start(t);
    t.sink?.({ kind: "preview.started", preview: { url: "http://localhost:5173", port: 5173, status: "ready" } });
    store.flushNow();
    expect(seen).toHaveBeenCalledWith({ type: "attention", tab: "browser" });
    store.stop();
  });

  it("sends orc messages as commands rather than optimistic rows", async () => {
    const store = new DaemonStore();
    const t = new FakeTransport();
    await store.start(t);
    t.sink?.({ kind: "snapshot", snapshot: demoSnapshot(0) });
    store.flushNow();
    const before = store.activeThread.length;
    await store.sendOrc("hello");
    expect(t.requests).toEqual(["orc_send"]);
    expect(store.activeThread.length).toBe(before);
    store.stop();
  });
});
