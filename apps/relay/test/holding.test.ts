/** AC5 — holding semantics: SQLite FIFO, 24 h TTL, dedupe, per-device order. */
import { describe, expect, it } from "vitest";

import { decodeEnvelopeHeader } from "@tamma/saqr-protocol/envelope";
import { HOLD_TTL_MS } from "@tamma/saqr-protocol/protocol";
import { bytesEqual } from "./harness/frames.js";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, deviceFrame, reconnectHost, registerDevice, startHost } from "./harness/scenario.js";

function commandIdsOf(frames: ArrayBuffer[]): string[] {
  return frames.map((f) => {
    const decoded = decodeEnvelopeHeader(f);
    if (!decoded.ok) throw new Error("bad frame");
    return decoded.header.commandId ?? "";
  });
}

describe("AC5 holding semantics", () => {
  it("persists holdable frames with a 24 h TTL while the host is offline and delivers them in per-device FIFO order", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await registerDevice(s, "phone-002");
    await s.host.close();

    const p1 = await connectDevice(s, "phone-001");
    const p2 = await connectDevice(s, "phone-002");
    expect(p1.lastControl("hello").hostOnline).toBe(false);

    const sent1 = [deviceFrame(s, "phone-001"), deviceFrame(s, "phone-001", { frameType: "prompt" }), deviceFrame(s, "phone-001")];
    const sent2 = [deviceFrame(s, "phone-002", { frameType: "webhook", dedupeKey: "hook:gh-delivery-77" }), deviceFrame(s, "phone-002")];
    // interleave the two devices
    await p1.send(sent1[0]!.frame);
    await p2.send(sent2[0]!.frame);
    await p1.send(sent1[1]!.frame);
    await p2.send(sent2[1]!.frame);
    await p1.send(sent1[2]!.frame);

    const receipts = p1.controls("hold.receipt");
    expect(receipts).toHaveLength(3);
    for (const r of receipts) {
      expect(r.state).toBe("held");
      expect(r.forwarded).toBe(false);
      expect(r.expiresAt - r.arrivedAt).toBe(HOLD_TTL_MS);
    }
    const rows = h.heldRows(s.hostId);
    expect(rows).toHaveLength(5);
    expect(rows.every((r) => r.state === "held" && r.has_body === 1)).toBe(true);

    const host = await reconnectHost(s);
    const flush = host.lastControl("hold.flush");
    expect(flush.count).toBe(5);
    const delivered = host.frames();
    expect(delivered).toHaveLength(5);
    // Byte-identical, and per-device order preserved.
    const ids = commandIdsOf(delivered);
    expect(ids.filter((id) => sent1.some((f) => f.commandId === id))).toEqual(sent1.map((f) => f.commandId));
    expect(ids.filter((id) => sent2.some((f) => f.commandId === id))).toEqual(sent2.map((f) => f.commandId));
    for (const f of [...sent1, ...sent2]) expect(delivered.some((d) => bytesEqual(d, f.frame))).toBe(true);
  });

  it("collapses retries of the same command_id: the host receives it exactly once", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");

    const original = deviceFrame(s, "phone-001");
    await phone.send(original.frame);
    // The phone lost the receipt and retries the same command (re-encrypted: different bytes, same id).
    const retry = deviceFrame(s, "phone-001", { commandId: original.commandId });
    await phone.send(retry.frame);
    await phone.send(retry.frame);

    const receipts = phone.controls("hold.receipt");
    expect(receipts.map((r) => [r.state, r.duplicate])).toEqual([
      ["held", false],
      ["held", true],
      ["held", true],
    ]);
    expect(h.heldRows(s.hostId)).toHaveLength(1);
    expect(h.counters(s.hostId)["duplicates_collapsed"]).toBe(2);

    const host = await reconnectHost(s);
    expect(host.frames()).toHaveLength(1);
    expect(bytesEqual(host.frames()[0] as ArrayBuffer, original.frame)).toBe(true);
  });

  it("refuses non-holdable frames (streams) for an offline host instead of holding them", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");
    await phone.send(deviceFrame(s, "phone-001", { holdable: false, frameType: "stream" }).frame);
    expect(phone.errors().map((e) => e.code)).toEqual(["HOST_OFFLINE"]);
    expect(h.heldRows(s.hostId)).toHaveLength(0);
  });

  it("refuses a holdable flag on a stream frame with a typed error", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    await phone.send(deviceFrame(s, "phone-001", { holdable: true, frameType: "stream" }).frame);
    expect(phone.errors().map((e) => e.code)).toEqual(["NOT_HOLDABLE"]);
  });

  it("holds even when the host is online until the host acks (a lost ack never loses the frame)", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    const f = deviceFrame(s, "phone-001");
    await phone.send(f.frame);
    expect(s.host.frames()).toHaveLength(1);
    expect(phone.lastControl("hold.receipt")).toMatchObject({ state: "held", forwarded: true });
    expect(h.heldRows(s.hostId)[0]).toMatchObject({ state: "held", has_body: 1 });

    await s.host.sendControl({ t: "ack", acks: [{ deviceId: "phone-001", dedupeKey: f.commandId }] });
    expect(s.host.lastControl("ack.result")).toEqual({ t: "ack.result", delivered: 1, unknown: 0 });
    expect(h.heldRows(s.hostId)[0]).toMatchObject({ state: "delivered", has_body: 0 });
    expect(phone.lastControl("hold.receipt")).toMatchObject({ state: "delivered", dedupeKey: f.commandId });
  });
});
