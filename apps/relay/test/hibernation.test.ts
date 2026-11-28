/**
 * AC4 — WebSocket Hibernation. The harness discards the DO instance on
 * `hibernate()`; only SQLite, alarms and accepted sockets (tags + serialized
 * attachments) survive, exactly like the runtime. Any state kept only in
 * memory would make these tests lose frames.
 */
import { describe, expect, it } from "vitest";

import { bytesEqual } from "./harness/frames.js";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, deviceFrame, reconnectHost, registerDevice, startHost } from "./harness/scenario.js";

describe("AC4 WebSocket Hibernation", () => {
  it("scripted idle-then-deliver × 50 cycles: zero lost frames in both directions", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    const startsBefore = h.slot(s.hostId).starts;

    const up: ArrayBuffer[] = [];
    const down: ArrayBuffer[] = [];
    for (let cycle = 0; cycle < 50; cycle += 1) {
      h.hibernate(s.hostId);
      expect(h.isAwake(s.hostId)).toBe(false);
      await h.advance(30_000); // idle

      const command = deviceFrame(s, "phone-001", { holdable: cycle % 2 === 0, frameType: cycle % 2 === 0 ? "command" : "event" });
      up.push(command.frame);
      await phone.send(command.frame); // wake-on-incoming-frame

      h.hibernate(s.hostId);
      const reply = deviceFrame(s, "phone-001", { holdable: false, frameType: "response" });
      down.push(reply.frame);
      await s.host.send(reply.frame);
    }

    expect(s.host.frames()).toHaveLength(50);
    expect(phone.frames()).toHaveLength(50);
    up.forEach((f, i) => expect(bytesEqual(s.host.frames()[i] as ArrayBuffer, f)).toBe(true));
    down.forEach((f, i) => expect(bytesEqual(phone.frames()[i] as ArrayBuffer, f)).toBe(true));
    expect(phone.errors()).toEqual([]);
    expect(s.host.errors()).toEqual([]);
    // Each wake is a constructor run: 2 per cycle, nothing more.
    expect(h.slot(s.hostId).starts - startsBefore).toBe(100);
  });

  it("keepalive pings are answered by the runtime auto-response without waking the DO (flat billable profile)", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    h.hibernate();
    const starts = h.slot(s.hostId).starts;
    for (let i = 0; i < 200; i += 1) {
      await h.advance(15_000);
      await phone.send("ping");
      await s.host.send("ping");
    }
    expect(h.slot(s.hostId).starts).toBe(starts);
    expect(h.isAwake(s.hostId)).toBe(false);
    expect(h.slot(s.hostId).autoResponses).toBe(400);
    expect(phone.received.filter((m) => m === "pong")).toHaveLength(200);
  });

  it("held frames, allowlist, dedupe map and wake registration survive hibernation; host reconnect after a wake flushes everything", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.sendControl({ t: "wake.register", endpointRef: "apns:device-token-ref-1", wakeCode: "wake-code-0001" });
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");
    const sent = [];
    for (let i = 0; i < 10; i += 1) {
      h.hibernate();
      const f = deviceFrame(s, "phone-001");
      sent.push(f);
      await phone.send(f.frame);
    }
    h.hibernate();
    // Duplicate after a wake still collapses (dedupe map is in SQLite, not memory).
    await phone.send(deviceFrame(s, "phone-001", { commandId: sent[3]!.commandId }).frame);
    expect(phone.lastControl("hold.receipt").duplicate).toBe(true);
    expect(h.wakes).toHaveLength(1); // cooldown is persisted too

    h.hibernate();
    const host = await reconnectHost(s);
    expect(host.frames()).toHaveLength(10);
    sent.forEach((f, i) => expect(bytesEqual(host.frames()[i] as ArrayBuffer, f.frame)).toBe(true));
  });

  it("routing is reconstructed from socket attachments after a wake (no in-memory socket map)", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await registerDevice(s, "phone-002");
    const p1 = await connectDevice(s, "phone-001");
    const p2 = await connectDevice(s, "phone-002");
    h.hibernate();
    await s.host.send(deviceFrame(s, "phone-002", { holdable: false, frameType: "event" }).frame);
    expect(p2.frames()).toHaveLength(1);
    expect(p1.frames()).toHaveLength(0);
    // attachments are tiny and serializable (runtime limit is 2 KiB)
    for (const { ws } of h.slot(s.hostId).state.sockets) {
      expect(JSON.stringify(ws.deserializeAttachment()).length).toBeLessThan(256);
    }
  });
});
