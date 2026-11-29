/**
 * AC10/AC11 — simulated abusive day: rate storms, queue fills, oversize
 * frames, DPoP churn and TTL churn against one host. Storage and in-memory
 * structures must stay bounded, every refused frame must be answered, and the
 * counters double as the cost-estimate input.
 */
import { describe, expect, it } from "vitest";

import { DEFAULT_LIMITS, HOLD_TTL_MS, MAX_FRAME_BYTES } from "@tamma/saqr-protocol/protocol";
import { RelayHarness, type TestClient } from "./harness/runtime.js";
import { connectDevice, deviceFrame, reconnectHost, registerDevice, startHost } from "./harness/scenario.js";

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;

async function diag(host: TestClient) {
  await host.sendControl({ t: "diag.query" });
  return host.lastControl("diag") as { counters: Record<string, number>; gauges: Record<string, number> };
}

describe("AC10 abusive-day soak", () => {
  it("keeps SQLite, queues and memory bounded through a simulated abusive day, then drains", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    const abusers = ["abuser-001", "abuser-002"];
    for (const id of [...abusers, "honest-001"]) await registerDevice(s, id);
    await s.host.sendControl({ t: "wake.register", endpointRef: "fcm:soak-ref", wakeCode: "wk_soak_000001" });
    await s.host.close();

    const L = DEFAULT_LIMITS;
    // Between throttled sweeps each device can add at most one holdable burst of tombstones.
    const slack = (abusers.length + 1) * L.rate.deviceHoldable.burst;
    const sockets = new Map<string, TestClient>();
    for (const id of [...abusers, "honest-001"]) sockets.set(id, await connectDevice(s, id));

    let sent = 0;
    let peakRows = 0;
    let peakDb = 0;
    const STEP = 2 * MINUTE;
    for (let t = 0; t < 24 * HOUR; t += STEP) {
      for (const id of abusers) {
        const phone = sockets.get(id)!;
        for (let i = 0; i < 40; i += 1) {
          await phone.send(deviceFrame(s, id, { padding: i % 10 === 0 ? 96 * 1024 : 512 }).frame);
          sent += 1;
        }
        for (let i = 0; i < 15; i += 1) {
          await phone.send(deviceFrame(s, id, { holdable: false, frameType: "stream", padding: 256 }).frame);
          sent += 1;
        }
        if (t % (30 * MINUTE) === 0) {
          await phone.send(new Uint8Array(MAX_FRAME_BYTES + 1024)); // oversize
          sent += 1;
          // DPoP churn: reconnect with a fresh proof (jti cache growth)
          await phone.close();
          sockets.set(id, await connectDevice(s, id));
        }
      }
      if (t % (10 * MINUTE) === 0) {
        await sockets.get("honest-001")!.send(deviceFrame(s, "honest-001").frame);
        sent += 1;
      }
      // The host drops by every 6 hours, drains and acks, then leaves again.
      if (t > 0 && t % (6 * HOUR) === 0) {
        const host = await reconnectHost(s);
        expect(host.frames().length).toBeLessThanOrEqual(L.maxHeldFramesPerHost);
        const rows = h.heldRows(s.hostId).filter((r) => r.state === "held");
        for (let i = 0; i < rows.length; i += L.maxAcksPerMessage) {
          const batch = rows.slice(i, i + L.maxAcksPerMessage);
          await host.sendControl({ t: "ack", acks: batch.map((r) => ({ deviceId: r.device_id, dedupeKey: r.dedupe_key })) });
          expect(host.lastControl("ack.result")).toEqual({ t: "ack.result", delivered: batch.length, unknown: 0 });
        }
        expect(host.errors()).toEqual([]);
        expect(h.heldRows(s.hostId).filter((r) => r.state === "held")).toHaveLength(0);
        await host.close();
      }

      const stats = h.rowStats(s.hostId);
      peakRows = Math.max(peakRows, stats.total);
      expect(stats.held).toBeLessThanOrEqual(L.maxHeldFramesPerHost);
      expect(stats.maxHeldPerDevice).toBeLessThanOrEqual(L.maxHeldFramesPerDevice);
      expect(stats.total - stats.held).toBeLessThanOrEqual(L.maxTombstonesPerHost + slack);
      peakDb = Math.max(peakDb, h.slot(s.hostId).state.sql.databaseSize);
      await h.advance(STEP);
    }

    // Every frame got an answer: forwarded/held receipt or a typed error. No silent drops.
    const deviceClients = h.slots
      .get(s.hostId)!
      .state.sockets.filter((x) => (x.ws.deserializeAttachment() as { r: string }).r === "device")
      .map((x) => x.ws.client);
    let answered = 0;
    for (const phone of deviceClients) {
      // Submit-time receipts only (held / duplicate / refused); delivered/expired pushes are notifications.
      answered += phone.controls("hold.receipt").filter((r) => r.duplicate || r.state === "held" || r.state === "refused").length;
      answered += phone.errors().length;
    }
    // QUEUE_FULL frames get both an error and a `refused` receipt; count them once.
    let doubleCounted = 0;
    for (const phone of deviceClients) {
      doubleCounted += phone.errors().filter((e) => e.code === "QUEUE_FULL").length;
    }
    expect(answered - doubleCounted).toBe(sent);

    const host = await reconnectHost(s);
    const { counters, gauges } = await diag(host);
    expect(gauges["queue_depth"]).toBeLessThanOrEqual(L.maxHeldFramesPerHost);
    expect(gauges["held_bytes"]).toBeLessThanOrEqual(L.maxHeldBytesPerHost);
    expect(gauges["jti_entries"]).toBeLessThanOrEqual(L.maxJtiEntries);
    expect(gauges["rate_buckets"]).toBeLessThanOrEqual(256);
    expect(peakRows).toBeLessThanOrEqual(L.maxHeldFramesPerHost + L.maxTombstonesPerHost + slack);
    expect(peakDb).toBeLessThan(L.maxHeldBytesPerHost + 32 * 1024 * 1024);
    expect(counters["frames_rate_limited"]).toBeGreaterThan(0);
    expect(counters["frames_too_large"]).toBeGreaterThan(0);
    expect(counters["error_QUEUE_FULL"]).toBeGreaterThan(0);
    expect(counters["error_HOST_OFFLINE"]).toBeGreaterThan(0);
    expect(counters["wake_sent"]).toBeLessThanOrEqual(24 * 60); // ≤ one per cooldown minute
    expect(counters["frames_in"]).toBe(sent);

    // A quiet day later: TTL sweep + delivered/receipt pruning drain the store.
    await host.close();
    await h.advance(HOLD_TTL_MS + L.receiptHardRetentionMs + HOUR);
    const after = h.heldRows(s.hostId);
    expect(after.filter((r) => r.state === "held")).toHaveLength(0);
    expect(after.filter((r) => r.has_body === 1)).toHaveLength(0);
    expect(after.length).toBe(0);
    const jti = h.slot(s.hostId).state.sql.db.prepare("SELECT COUNT(*) AS c FROM dpop_jti").get() as { c: number };
    expect(Number(jti.c)).toBe(0);
  });
});
