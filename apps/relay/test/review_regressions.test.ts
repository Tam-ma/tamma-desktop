/**
 * Regression tests for the independent security review of the relay core.
 * Each block names the finding it pins.
 */
import { describe, expect, it } from "vitest";

import { decodeEnvelopeHeader } from "@tamma/saqr-protocol/envelope";
import { DEFAULT_LIMITS, HOLD_TTL_MS } from "@tamma/saqr-protocol/protocol";
import { handleRequest } from "@tamma/saqr-relay/worker";
import { bytesEqual, makeFrame } from "./harness/frames.js";
import { makeDpopProof, makeKey } from "./harness/keys.js";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, deviceFrame, reconnectHost, registerDevice, startHost, syncAllowlist } from "./harness/scenario.js";

const fastHolds = { ...DEFAULT_LIMITS.rate, deviceHoldable: { ratePerSec: 10_000, burst: 10_000 } };

describe("review #1: budgets cannot be reset by reconnecting", () => {
  it("keeps the holdable budget across reconnects and rate-limits reconnect churn", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    let phone = await connectDevice(s, "phone-001");
    for (let i = 0; i < DEFAULT_LIMITS.rate.deviceHoldable.burst; i += 1) await phone.send(deviceFrame(s, "phone-001").frame);
    await phone.close();
    phone = await connectDevice(s, "phone-001");
    await phone.send(deviceFrame(s, "phone-001").frame);
    expect(phone.errors().map((e) => e.code)).toEqual(["RATE_LIMITED"]);

    // connect bucket: burst 10 (2 used above)
    const key = s.devices.get("phone-001")!;
    const results = [];
    for (let i = 0; i < 9; i += 1) {
      const r = await h.connect({ role: "device", hostId: s.hostId, key, deviceId: "phone-001" });
      results.push(r.ok ? 101 : r.status);
      if (r.ok) await r.client.close();
    }
    expect(results.slice(0, 8)).toEqual(Array(8).fill(101));
    expect(results[8]).toBe(429);
  });
});

describe("review #2: one device cannot evict another device's receipts", () => {
  it("per-device tombstone caps + priority eviction keep the victim's delivered and expired records", async () => {
    const h = new RelayHarness({
      limits: { maxHeldFramesPerDevice: 5, maxTombstonesPerDevice: 20, maxTombstonesPerHost: 50, rate: fastHolds },
    });
    const s = await startHost(h);
    await registerDevice(s, "victim-001");
    await registerDevice(s, "abuser-001");
    await s.host.close();
    const victim = await connectDevice(s, "victim-001");
    const abuser = await connectDevice(s, "abuser-001");

    const expiredCmd = deviceFrame(s, "victim-001");
    await victim.send(expiredCmd.frame);
    await h.advance(HOLD_TTL_MS + 1);
    const host = await reconnectHost(s);
    const deliveredCmd = deviceFrame(s, "victim-001");
    await victim.send(deliveredCmd.frame);
    await host.sendControl({ t: "ack", acks: [{ deviceId: "victim-001", dedupeKey: deliveredCmd.commandId }] });
    await host.close();

    for (let i = 0; i < 400; i += 1) {
      await abuser.send(deviceFrame(s, "abuser-001", { padding: 4 }).frame);
      if (i % 80 === 79) await h.advance(2_000); // stay under frame budget; let sweeps run
    }
    await h.advance(2_000);
    await victim.sendControl({ t: "hold.query", dedupeKeys: [expiredCmd.commandId, deliveredCmd.commandId] });
    const states = victim.lastControl("hold.states");
    expect(states.unknown).toEqual([]);
    expect(states.items.map((i: { state: string }) => i.state).sort()).toEqual(["delivered", "expired"]);
    // a late retry of the delivered command still collapses (no double execution)
    await victim.send(deviceFrame(s, "victim-001", { commandId: deliveredCmd.commandId }).frame);
    expect(victim.lastControl("hold.receipt")).toMatchObject({ duplicate: true, state: "delivered" });
    // and the abuser is confined to its own caps
    const abuserRows = h.heldRows(s.hostId).filter((r) => r.device_id === "abuser-001");
    expect(abuserRows.filter((r) => r.state !== "held").length).toBeLessThanOrEqual(20 + DEFAULT_LIMITS.rate.deviceFrames.burst);
  });
});

describe("review #3: sent-but-unacked frames are never reported as plainly undelivered", () => {
  it("expires a frame the host received but never acked as DELIVERY_UNCONFIRMED with deliveryAttempts", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    const sent = deviceFrame(s, "phone-001");
    await phone.send(sent.frame);
    expect(phone.lastControl("hold.receipt")).toMatchObject({ state: "held", forwarded: true, deliveryAttempts: 1 });
    await s.host.close(); // never acks
    const never = deviceFrame(s, "phone-001");
    await phone.send(never.frame);
    await h.advance(HOLD_TTL_MS + 1);

    const receipts = phone.controls("hold.receipt").filter((r) => r.state === "expired");
    const bySent = Object.fromEntries(receipts.map((r) => [r.dedupeKey, r]));
    expect(bySent[sent.commandId]).toMatchObject({ reason: "DELIVERY_UNCONFIRMED" });
    expect(bySent[sent.commandId].deliveryAttempts).toBeGreaterThanOrEqual(1);
    expect(bySent[never.commandId]).toMatchObject({ reason: null, deliveryAttempts: 0 });
  });
});

describe("review #4: unauthenticated probes cannot create storage or force writes", () => {
  it("device/pairing attempts against a host that never connected write nothing", async () => {
    const h = new RelayHarness();
    const someone = await makeKey();
    const fakeHost = "never-connected-host-0001";
    const r1 = await h.connect({ role: "device", hostId: fakeHost, key: someone, deviceId: "phone-001" });
    const r2 = await h.connect({ role: "pairing", hostId: fakeHost, key: someone, pairingHandle: "pairing-handle-0000000001" });
    expect(r1).toMatchObject({ ok: false, code: "DEVICE_UNKNOWN" });
    expect(r2).toMatchObject({ ok: false, code: "DEVICE_UNKNOWN" });
    const tables = h.slot(fakeHost).state.sql.db.prepare("SELECT COUNT(*) AS c FROM sqlite_master").get() as { c: number };
    expect(Number(tables.c)).toBe(0);
  });

  it("refused attempts on a real host do not force a counters write", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    const before = h.counters(s.hostId)["ingress_refused"] ?? 0;
    for (let i = 0; i < 5; i += 1) await h.connect({ role: "device", hostId: s.hostId, key: await makeKey(), deviceId: "phone-999" });
    expect(h.counters(s.hostId)["ingress_refused"] ?? 0).toBe(before); // in memory only…
    await s.host.sendControl({ t: "diag.query" });
    expect(s.host.lastControl("diag").counters.ingress_refused).toBe(before + 5); // …persisted with the next real write
  });

  it("an optional ingress rate limiter refuses before DPoP verification or any DO work", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    let calls = 0;
    const env = { ...h.env, INGRESS_RATE_LIMITER: { limit: async () => ({ success: ++calls <= 1 }) } };
    const url = h.connectUrl({ role: "device", hostId: s.hostId, deviceId: "phone-001" });
    const key = await makeKey();
    const req = async () =>
      handleRequest(
        new Request(url, { headers: { upgrade: "websocket", dpop: await makeDpopProof(key, "GET", url, h.now) } }),
        env,
        { now: h.now },
      );
    expect((await req()).status).toBe(403); // passes the limiter, refused by the allowlist
    const limited = await req();
    expect(limited.status).toBe(429);
    expect(((await limited.json()) as { error: { code: string } }).error.code).toBe("RATE_LIMITED");
  });
});

describe("review #5: a provisional pairing socket never outlives its intent", () => {
  it("refuses frames and closes the socket after the intent expires; the sweep closes idle ones", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await s.host.sendControl({ t: "pairing.open", pairingHandle: "pairing-handle-expiring-01", ttlMs: 60_000 });
    const k1 = await makeKey();
    const k2 = await makeKey();
    const p1 = await h.mustConnect({ role: "pairing", hostId: s.hostId, key: k1, pairingHandle: "pairing-handle-expiring-01" });
    const p2 = await h.mustConnect({ role: "pairing", hostId: s.hostId, key: k2, pairingHandle: "pairing-handle-expiring-01" });
    const pairing = () => makeFrame({ hostId: s.hostId, deviceId: k1.jkt, frameType: "pairing" }, new Uint8Array(16));
    await h.advance(59_500);
    await p1.send(pairing()); // intent still live: forwarded (this message also ran the sweep)
    expect(s.host.frames()).toHaveLength(1);
    await h.advance(700); // past expiry, inside the 1 s sweep throttle → the frame-path re-check fires
    await p1.send(pairing());
    expect(p1.errors()[0]?.code).toBe("PAIRING_UNAVAILABLE");
    expect(p1.closed?.code).toBe(4004);
    expect(s.host.frames()).toHaveLength(1);
    await h.advance(2_000);
    await s.host.sendControl({ t: "diag.query" }); // any event runs the sweep
    expect(p2.closed?.code).toBe(4004);
  });
});

describe("review #6/#7: key rotation and stale mirrors fail closed", () => {
  it("rotating a device key refuses frames held under the old key", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    await phone.send(deviceFrame(s, "phone-001").frame); // forwarded live, unacked → still held
    s.devices.set("phone-001", await makeKey());
    await syncAllowlist(s);
    expect(phone.closed?.code).toBe(4003);
    expect(h.heldRows(s.hostId)[0]).toMatchObject({ state: "refused", has_body: 0 });
    const host = await reconnectHost(s);
    expect(host.frames()).toHaveLength(0);
  });

  it("pairing.approve re-keying an existing deviceId closes old-key sessions and refuses old-key held frames", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const oldPhone = await connectDevice(s, "phone-001");
    await oldPhone.send(deviceFrame(s, "phone-001").frame); // forwarded live, unacked → still held
    await s.host.sendControl({ t: "pairing.open", pairingHandle: "pairing-handle-rekey-00001", ttlMs: 60_000 });
    const newKey = await makeKey();
    await s.host.sendControl({ t: "pairing.approve", pairingHandle: "pairing-handle-rekey-00001", deviceId: "phone-001", jkt: newKey.jkt });
    expect(oldPhone.closed).toEqual({ code: 4003, reason: "HOST_REVOKED" });
    expect(h.heldRows(s.hostId)[0]).toMatchObject({ state: "refused", has_body: 0 });
    const oldAgain = await h.connect({ role: "device", hostId: s.hostId, key: s.devices.get("phone-001")!, deviceId: "phone-001" });
    expect(oldAgain).toMatchObject({ ok: false, code: "DEVICE_UNKNOWN" });
    expect((await h.connect({ role: "device", hostId: s.hostId, key: newKey, deviceId: "phone-001" })).ok).toBe(true);
    const host = await reconnectHost(s);
    expect(host.frames()).toHaveLength(0);
  });

  it("a stale mirror closes already-connected device sockets, not just new attaches", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    s.generation += 1; // host's registry moved on while the mirror did not
    await reconnectHost(s);
    expect(phone.closed).toEqual({ code: 4008, reason: "ALLOWLIST_STALE" });
  });
});

describe("review #8/#9: flush happens post-handshake, in order, paged", () => {
  it("does not forward holdable frames live until the host syncs, preserving per-device FIFO", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");
    const a = deviceFrame(s, "phone-001");
    await phone.send(a.frame);
    const host = await reconnectHost(s, { sync: false });
    expect(host.controls("hold.flush")).toHaveLength(0);
    const b = deviceFrame(s, "phone-001");
    await phone.send(b.frame);
    expect(phone.lastControl("hold.receipt")).toMatchObject({ forwarded: false, state: "held" });
    expect(host.frames()).toHaveLength(0);
    await host.sendControl({ t: "hold.sync" });
    expect(host.frames()).toHaveLength(2);
    expect(bytesEqual(host.frames()[0] as ArrayBuffer, a.frame)).toBe(true);
    expect(bytesEqual(host.frames()[1] as ArrayBuffer, b.frame)).toBe(true);
  });

  it("flushes a backlog larger than one page in order", async () => {
    const h = new RelayHarness({ limits: { rate: fastHolds } });
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");
    const ids: string[] = [];
    for (let i = 0; i < 75; i += 1) {
      const f = deviceFrame(s, "phone-001");
      ids.push(f.commandId);
      await phone.send(f.frame);
      if (i % 40 === 39) await h.advance(2_000);
    }
    const host = await reconnectHost(s);
    expect(host.lastControl("hold.flush").count).toBe(75);
    const got = host.frames().map((f) => {
      const d = decodeEnvelopeHeader(f);
      return d.ok ? d.header.commandId : "";
    });
    expect(got).toEqual(ids);
  });
});

describe("review #10: key-mode hold queries never drop keys", () => {
  it("answers every requested key even when limit is smaller", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    const f = deviceFrame(s, "phone-001");
    await phone.send(f.frame);
    await phone.sendControl({ t: "hold.query", dedupeKeys: [f.commandId, "missing-key-001", "missing-key-002"], limit: 1 });
    const res = phone.lastControl("hold.states");
    expect(res.items).toHaveLength(1);
    expect(res.unknown).toEqual(["missing-key-001", "missing-key-002"]);
  });
});
