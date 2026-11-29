/**
 * AC7 — host reconnect delivery + the ambiguous-loss scenario. The relay
 * delivers at-least-once until acked and collapses phone retries; the daemon's
 * `command_receipts` (modelled here) makes execution at-most-once.
 */
import { describe, expect, it } from "vitest";

import { decodeEnvelopeHeader } from "@tamma/saqr-protocol/envelope";
import { RelayHarness, type TestClient } from "./harness/runtime.js";
import { connectDevice, deviceFrame, reconnectHost, registerDevice, startHost } from "./harness/scenario.js";

/** Minimal model of the daemon side: command_receipts idempotency keyed by command id. */
class FakeDaemon {
  readonly receipts = new Map<string, { receiptId: string; executions: number }>();
  executions = 0;

  /** Ingest every frame the host socket has received since `from`; returns ack entries. */
  ingest(host: TestClient, from = 0): { deviceId: string; dedupeKey: string }[] {
    const acks: { deviceId: string; dedupeKey: string }[] = [];
    for (const frame of host.frames().slice(from)) {
      const decoded = decodeEnvelopeHeader(frame);
      if (!decoded.ok) continue;
      const key = decoded.header.dedupeKey ?? decoded.header.commandId ?? "";
      const existing = this.receipts.get(key);
      if (!existing) {
        this.executions += 1;
        this.receipts.set(key, { receiptId: `receipt-${this.receipts.size + 1}`, executions: 1 });
      }
      acks.push({ deviceId: decoded.header.deviceId, dedupeKey: key });
    }
    return acks;
  }
}

describe("AC7 host reconnect delivery", () => {
  it("delivers held frames in order on reconnect and stops after the host acks", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");
    const frames = [deviceFrame(s, "phone-001"), deviceFrame(s, "phone-001"), deviceFrame(s, "phone-001")];
    for (const f of frames) await phone.send(f.frame);

    const daemon = new FakeDaemon();
    const host = await reconnectHost(s);
    const acks = daemon.ingest(host);
    expect(acks.map((a) => a.dedupeKey)).toEqual(frames.map((f) => f.commandId));
    await host.sendControl({ t: "ack", acks });
    expect(host.lastControl("ack.result")).toEqual({ t: "ack.result", delivered: 3, unknown: 0 });
    expect(phone.controls("hold.receipt").filter((r) => r.state === "delivered")).toHaveLength(3);

    const again = await reconnectHost(s);
    expect(again.lastControl("hold.flush").count).toBe(0);
    expect(again.frames()).toHaveLength(0);
  });

  it("ambiguous loss: ack lost + phone re-sends → DO dedupe + daemon receipts = one execution", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    let phone = await connectDevice(s, "phone-001");
    const command = deviceFrame(s, "phone-001");
    await phone.send(command.frame);
    const daemon = new FakeDaemon();

    // 1) Host reconnects, executes, but its ack is lost (connection drops first).
    let host = await reconnectHost(s);
    const lostAcks = daemon.ingest(host);
    expect(lostAcks).toHaveLength(1);
    await host.drop();
    expect(h.heldRows(s.hostId)[0]?.state).toBe("held"); // honest: not yet acknowledged

    // 2) The phone also lost its connection and retries the same command id.
    await phone.drop();
    phone = await connectDevice(s, "phone-001");
    await phone.send(deviceFrame(s, "phone-001", { commandId: command.commandId }).frame);
    expect(phone.lastControl("hold.receipt")).toMatchObject({ duplicate: true, state: "held" });
    expect(h.heldRows(s.hostId)).toHaveLength(1);

    // 3) Host reconnects: the relay redelivers once; daemon receipts dedupe execution; ack lands.
    host = await reconnectHost(s);
    expect(host.frames()).toHaveLength(1);
    const acks = daemon.ingest(host);
    await host.sendControl({ t: "ack", acks });
    expect(daemon.executions).toBe(1);
    expect(h.heldRows(s.hostId)[0]?.state).toBe("delivered");
    expect(phone.lastControl("hold.receipt")).toMatchObject({ state: "delivered" });

    // 4) A late retry after delivery still collapses (tombstone) and is never re-sent.
    await phone.send(deviceFrame(s, "phone-001", { commandId: command.commandId }).frame);
    expect(phone.lastControl("hold.receipt")).toMatchObject({ duplicate: true, state: "delivered" });
    expect(host.frames()).toHaveLength(1);
    expect(daemon.executions).toBe(1);
  });

  it("acks are idempotent and unknown acks are counted, not trusted", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    const f = deviceFrame(s, "phone-001");
    await phone.send(f.frame);
    const ack = { deviceId: "phone-001", dedupeKey: f.commandId };
    await s.host.sendControl({ t: "ack", acks: [ack, ack, { deviceId: "phone-009", dedupeKey: "unknown-key-1" }] });
    expect(s.host.lastControl("ack.result")).toEqual({ t: "ack.result", delivered: 1, unknown: 2 });
  });
});
