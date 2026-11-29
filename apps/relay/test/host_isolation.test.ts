/** AC1 — per-host DO isolation, byte-level cross-tenant assertion. */
import { describe, expect, it } from "vitest";

import { INTERNAL_HEADERS } from "@tamma/saqr-relay/host-do";
import { bytesEqual, containsAscii } from "./harness/frames.js";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, deviceFrame, registerDevice, startHost } from "./harness/scenario.js";

describe("AC1 per-host Durable Object isolation", () => {
  it("routes each host to exactly one DO and never leaks frames across tenants", async () => {
    const h = new RelayHarness();
    const a = await startHost(h);
    const b = await startHost(h);
    await registerDevice(a, "phone-a1");
    await registerDevice(b, "phone-b1");
    const phoneA = await connectDevice(a, "phone-a1");
    const phoneB = await connectDevice(b, "phone-b1");

    // One DO per hostId, keyed by name; nothing else was created.
    expect([...h.slots.keys()].sort()).toEqual([a.hostId, b.hostId].sort());

    const fromA = deviceFrame(a, "phone-a1", { canary: "CANARY-TENANT-A" });
    const fromB = deviceFrame(b, "phone-b1", { canary: "CANARY-TENANT-B" });
    await phoneA.send(fromA.frame);
    await phoneB.send(fromB.frame);

    expect(a.host.frames()).toHaveLength(1);
    expect(b.host.frames()).toHaveLength(1);
    expect(bytesEqual(a.host.frames()[0] as ArrayBuffer, fromA.frame)).toBe(true);
    expect(bytesEqual(b.host.frames()[0] as ArrayBuffer, fromB.frame)).toBe(true);

    // Byte-level: A's canary never appears in B's sockets or B's DO state, and vice versa.
    for (const m of [...b.host.received, ...phoneB.received]) {
      if (m instanceof ArrayBuffer) expect(containsAscii(m, "CANARY-TENANT-A")).toBe(false);
      else expect(m.includes("CANARY-TENANT-A")).toBe(false);
    }
    expect(JSON.stringify(h.dumpState(b.hostId, true))).not.toContain("CANARY-TENANT-A");
    expect(JSON.stringify(h.dumpState(a.hostId, true))).not.toContain("CANARY-TENANT-B");
    // Hosts don't see each other's devices.
    expect(h.heldRows(a.hostId).every((r) => r.device_id === "phone-a1")).toBe(true);
    expect(h.heldRows(b.hostId).every((r) => r.device_id === "phone-b1")).toBe(true);
  });

  it("refuses a frame whose routing header names another host", async () => {
    const h = new RelayHarness();
    const a = await startHost(h);
    const b = await startHost(h);
    await registerDevice(a, "phone-a1");
    const phoneA = await connectDevice(a, "phone-a1");
    const spoofed = deviceFrame({ hostId: b.hostId }, "phone-a1", { canary: "CANARY-SPOOF" });
    await phoneA.send(spoofed.frame);
    expect(phoneA.errors().map((e) => e.code)).toEqual(["ROUTING_MISMATCH"]);
    expect(b.host.frames()).toHaveLength(0);
    expect(a.host.frames()).toHaveLength(0);
  });

  it("refuses a device spoofing another device id on its authenticated socket", async () => {
    const h = new RelayHarness();
    const a = await startHost(h);
    await registerDevice(a, "phone-a1");
    await registerDevice(a, "phone-a2");
    const phone1 = await connectDevice(a, "phone-a1");
    await phone1.send(deviceFrame(a, "phone-a2").frame);
    expect(phone1.errors()[0]?.code).toBe("ROUTING_MISMATCH");
    expect(h.heldRows(a.hostId)).toHaveLength(0);
  });

  it("a DO binds to its first host id and refuses any other (defense in depth)", async () => {
    const h = new RelayHarness();
    const a = await startHost(h);
    const instance = h.instanceFor(h.slot(a.hostId));
    const response = await instance.fetch(
      new Request("https://host-relay.internal/connect", {
        headers: {
          upgrade: "websocket",
          [INTERNAL_HEADERS.hostId]: "another-host-id-0000",
          [INTERNAL_HEADERS.role]: "host",
          [INTERNAL_HEADERS.jkt]: "another-host-id-0000",
          [INTERNAL_HEADERS.jti]: "jti-isolation-0001",
        },
      }),
    );
    expect(response.status).toBe(409);
    expect(((await response.json()) as { error: { code: string } }).error.code).toBe("HOST_MISMATCH");
  });

  it("host→device frames reach only the addressed device", async () => {
    const h = new RelayHarness();
    const a = await startHost(h);
    await registerDevice(a, "phone-a1");
    await registerDevice(a, "phone-a2");
    const p1 = await connectDevice(a, "phone-a1");
    const p2 = await connectDevice(a, "phone-a2");
    const reply = deviceFrame(a, "phone-a2", { holdable: false, frameType: "response", canary: "CANARY-REPLY" });
    await a.host.send(reply.frame);
    expect(p2.frames()).toHaveLength(1);
    expect(bytesEqual(p2.frames()[0] as ArrayBuffer, reply.frame)).toBe(true);
    expect(p1.frames()).toHaveLength(0);
  });
});
