import { expect, it, vi } from "vitest";
import { StartTransport } from "../../test/fixtures/start-transport";
import { DaemonStore } from "./daemon.svelte";

async function workflowTransport() {
  const t = new StartTransport([{ ok: true }]);
  const info = await t.connect();
  const status = info.daemonStatus!;
  const daemon = { ...status.daemon!, features: ["workflows", "providers"] };
  vi.spyOn(t, "connect").mockResolvedValue({ ...info, daemonStatus: { ...status, daemon } });
  return { t, daemon };
}

it("keeps a working connection and loads composer accounts if the initial workflow reads fail", async () => {
  const store = new DaemonStore();
  const { t } = await workflowTransport();
  vi.spyOn(store, "call").mockImplementation(async op => {
    if (op.op === "governance_dial_get") throw new Error("Policy unavailable");
    if (op.op === "provider_account_list") return { accounts: [{ instance_id: "editor", vendor: "test", models: ["small"], default_model: "small" }] };
    return {};
  });
  try {
    await store.start(t);
    await vi.waitFor(() => expect(store.chatModel).toEqual({ instance_id: "editor", model: "small" }));
    expect(store.isLive).toBe(true);
    expect(store.policyReadError).toBe("Policy unavailable");
    expect(store.state.decisions).toEqual([]);
  } finally { store.stop(); }
});

it("retains pending state when hydration of a pairing event fails", async () => {
  const store = new DaemonStore();
  const t = new StartTransport([{ ok: true }]);
  await store.start(t);
  try {
    t.sink?.({ kind: "tammad.events", highWater: "1", reset: false, events: [{
      type: "DEVICE.PAIRING.REQUESTED", seq: "1", event_id: "pair", schema_version: 1,
      recorded_at: "2026-01-01T00:00:00Z", correlation_id: "request", tags: [],
      payload: { requestId: "request", deviceId: "phone", label: "Test phone", platform: "ios", requestedAt: 1200 },
    }] });
    store.flushNow();
    await Promise.resolve();
    expect(store.state.pendingPairings).toMatchObject([{ requestId: "request", deviceId: "phone", label: "Test phone" }]);
    expect(store.isLive).toBe(true);
  } finally { store.stop(); }
});

it("keeps the desktop-owned daemon connected despite failed bootstrap reads after restart", async () => {
  const store = new DaemonStore();
  const { daemon } = await workflowTransport();
  vi.spyOn(store, "request").mockImplementation(async cmd => {
    if (cmd === "daemon_restart") return { outcome: "restarted", daemon };
    throw new Error("Busy after restart");
  });
  await expect(store.restartOwnedDaemon(true)).resolves.toBe(true);
  expect(store.state.live).toMatchObject({ state: "connected", daemon: { storeId: daemon.storeId } });
  expect(store.restartError).toBeNull();
  expect(store.restartingDaemon).toBe(false);
});
