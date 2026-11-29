/** AC6 — honest hold states, 24 h expiry receipts, host audit list, receipt pruning. */
import { describe, expect, it } from "vitest";

import { HOLD_TTL_MS } from "@tamma/saqr-protocol/protocol";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, deviceFrame, reconnectHost, registerDevice, startHost, syncAllowlist } from "./harness/scenario.js";

const HOUR = 3_600_000;

describe("AC6 honest hold states and expiry", () => {
  it("answers hold-state queries with the four honest states", async () => {
    const h = new RelayHarness({ limits: { maxHeldFramesPerDevice: 1 } });
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");

    // expired: held while the host stays away for > 24 h
    const expired = deviceFrame(s, "phone-001");
    await phone.send(expired.frame);
    await h.advance(HOLD_TTL_MS + 1);

    // delivered: held, then acked by the host
    const delivered = deviceFrame(s, "phone-001");
    await phone.send(delivered.frame);
    const host = await reconnectHost(s);
    await host.sendControl({ t: "ack", acks: [{ deviceId: "phone-001", dedupeKey: delivered.commandId }] });
    await host.close();

    // held: waiting for the host; refused: the per-device cap (1) is full
    const held = deviceFrame(s, "phone-001");
    await phone.send(held.frame);
    const refused = deviceFrame(s, "phone-001");
    await phone.send(refused.frame);
    expect(phone.errors().map((e) => e.code)).toEqual(["QUEUE_FULL"]);

    phone.clear();
    await phone.sendControl({
      t: "hold.query",
      dedupeKeys: [delivered.commandId, expired.commandId, refused.commandId, held.commandId, "never-sent-key-01"],
    });
    const states = phone.lastControl("hold.states");
    const byKey = Object.fromEntries(states.items.map((i: { dedupeKey: string }) => [i.dedupeKey, i]));
    expect(byKey[delivered.commandId]).toMatchObject({ state: "delivered" });
    expect(byKey[expired.commandId]).toMatchObject({ state: "expired" });
    expect(byKey[expired.commandId].expiredAt).not.toBeNull();
    expect(byKey[refused.commandId]).toMatchObject({ state: "refused", reason: "QUEUE_FULL" });
    expect(byKey[held.commandId]).toMatchObject({ state: "held" });
    expect(states.unknown).toEqual(["never-sent-key-01"]);

    // A refused (QUEUE_FULL) command may be retried once there is room.
    const host2 = await reconnectHost(s);
    await host2.sendControl({ t: "ack", acks: [{ deviceId: "phone-001", dedupeKey: held.commandId }] });
    await phone.send(deviceFrame(s, "phone-001", { commandId: refused.commandId }).frame);
    expect(phone.lastControl("hold.receipt")).toMatchObject({ dedupeKey: refused.commandId, state: "held", duplicate: false });
  });

  it("paginates the full hold-state listing (50 per page)", async () => {
    const h = new RelayHarness({ limits: { rate: { ...(await import("@tamma/saqr-protocol/protocol")).DEFAULT_LIMITS.rate, deviceHoldable: { ratePerSec: 1000, burst: 1000 } } } });
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");
    for (let i = 0; i < 60; i += 1) await phone.send(deviceFrame(s, "phone-001").frame);
    await phone.sendControl({ t: "hold.query" });
    const page1 = phone.lastControl("hold.states");
    expect(page1.items).toHaveLength(50);
    expect(page1.nextCursor).not.toBeNull();
    await phone.sendControl({ t: "hold.query", cursor: page1.nextCursor });
    const page2 = phone.lastControl("hold.states");
    expect(page2.items).toHaveLength(10);
    expect(page2.nextCursor).toBeNull();
  });

  it("expires at exactly 24 h with an explicit receipt pushed to a connected phone and purges the ciphertext", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");
    const f = deviceFrame(s, "phone-001");
    await phone.send(f.frame);

    await h.advance(HOLD_TTL_MS - 1);
    expect(h.heldRows(s.hostId)[0]?.state).toBe("held");
    phone.clear();
    await h.advance(1); // the DO alarm fires exactly at expiresAt
    const receipt = phone.lastControl("hold.receipt");
    expect(receipt).toMatchObject({ state: "expired", dedupeKey: f.commandId, commandId: f.commandId });
    expect(h.heldRows(s.hostId)[0]).toMatchObject({ state: "expired", has_body: 0 });
  });

  it("lazily expires on access even if no alarm has run (query never reports a stale `held`)", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");
    const f = deviceFrame(s, "phone-001");
    await phone.send(f.frame);
    h.slot(s.hostId).state.alarmAt = null; // simulate a missed alarm
    h.now += HOLD_TTL_MS + 5;
    await phone.sendControl({ t: "hold.query", dedupeKeys: [f.commandId] });
    expect(phone.lastControl("hold.states").items[0].state).toBe("expired");
  });

  it("pushes unacked expiry receipts to a phone that reconnects later, and prunes them 24 h after its ack", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    let phone = await connectDevice(s, "phone-001");
    const f = deviceFrame(s, "phone-001");
    await phone.send(f.frame);
    await phone.close();
    await h.advance(HOLD_TTL_MS + HOUR);

    phone = await connectDevice(s, "phone-001");
    const pushed = phone.lastControl("hold.states");
    expect(pushed.items).toEqual([expect.objectContaining({ dedupeKey: f.commandId, state: "expired" })]);

    // Host learns about it on reconnect (audit list), then the phone acks the receipt.
    const host = await reconnectHost(s);
    expect(host.lastControl("hold.expired").items).toEqual([
      expect.objectContaining({ deviceId: "phone-001", dedupeKey: f.commandId, commandId: f.commandId }),
    ]);
    await phone.sendControl({ t: "receipt.ack", dedupeKeys: [f.commandId] });
    expect(phone.lastControl("receipt.ok")).toEqual({ t: "receipt.ok", acked: 1 });

    await h.advance(24 * HOUR - 1000);
    expect(h.heldRows(s.hostId)).toHaveLength(1);
    await h.advance(2 * HOUR);
    await phone.sendControl({ t: "hold.query", dedupeKeys: [f.commandId] }); // triggers a sweep
    expect(h.heldRows(s.hostId)).toHaveLength(0);
  });

  it("the host audit list is delivered once (not re-sent on every reconnect)", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");
    await phone.send(deviceFrame(s, "phone-001").frame);
    await h.advance(HOLD_TTL_MS + 1);
    const first = await reconnectHost(s);
    expect(first.controls("hold.expired")).toHaveLength(1);
    const second = await reconnectHost(s);
    expect(second.controls("hold.expired")).toHaveLength(0);
    expect(first.closed?.code).toBe(4001); // superseded
  });

  it("revoking a device turns its held frames into honest `refused` rows with no ciphertext", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const host = s.host;
    await host.close();
    const phone = await connectDevice(s, "phone-001");
    await phone.send(deviceFrame(s, "phone-001").frame);
    await reconnectHost(s);
    await s.host.sendControl({ t: "ack", acks: [] });
    s.devices.delete("phone-001");
    // flush delivered it but no ack — revoke before ack
    await syncAllowlist(s);
    expect(phone.closed?.code).toBe(4003);
    expect(h.heldRows(s.hostId)[0]).toMatchObject({ state: "refused", has_body: 0 });
  });
});
