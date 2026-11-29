/** AC3 — bounded frames and typed, honest rate/queue errors (no silent drops). */
import { describe, expect, it } from "vitest";

import { DEFAULT_LIMITS, MAX_CONTROL_BYTES, MAX_FRAME_BYTES } from "@tamma/saqr-protocol/protocol";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, deviceFrame, registerDevice, startHost } from "./harness/scenario.js";

describe("AC3 bounded frames and rate limits", () => {
  it("refuses frames over 1 MiB with FRAME_TOO_LARGE and accepts one at exactly the cap", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");

    const opts = { holdable: false, frameType: "event", commandId: "cmd-size-probe-001" } as const; // even envelope overhead
    const probe = deviceFrame(s, "phone-001", { ...opts, padding: 0 });
    const overhead = probe.frame.byteLength - 6; // fakeCiphertext(…, 0) = the 6-byte canary "opaque"
    const padding = (MAX_FRAME_BYTES - overhead - 6) / 2;
    const exact = deviceFrame(s, "phone-001", { ...opts, padding: Math.floor(padding) });
    if (exact.frame.byteLength !== MAX_FRAME_BYTES) throw new Error(`odd overhead ${overhead}`);
    expect(exact.frame.byteLength).toBe(MAX_FRAME_BYTES);
    await phone.send(exact.frame);
    expect(phone.errors()).toEqual([]);
    expect(s.host.frames()).toHaveLength(1);

    const tooBig = new Uint8Array(MAX_FRAME_BYTES + 1);
    tooBig.set(new Uint8Array(exact.frame));
    await phone.send(tooBig);
    expect(phone.errors().map((e) => e.code)).toEqual(["FRAME_TOO_LARGE"]);
    expect(s.host.frames()).toHaveLength(1);
    expect(h.counters(s.hostId)["frames_too_large"]).toBe(1);
  });

  it("per-device frame rate storms get typed RATE_LIMITED errors with retryAfterMs — every frame is answered", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    const burst = DEFAULT_LIMITS.rate.deviceFrames.burst;
    const total = burst + 25;
    for (let i = 0; i < total; i += 1) await phone.send(deviceFrame(s, "phone-001", { holdable: false, frameType: "event", padding: 8 }).frame);
    const errors = phone.errors();
    expect(s.host.frames().length + errors.length).toBe(total); // forwarded or explicitly refused
    expect(errors).toHaveLength(25);
    expect(errors.every((e) => e.code === "RATE_LIMITED" && (e.retryAfterMs ?? 0) > 0)).toBe(true);

    await h.advance(2_000); // refill
    await phone.send(deviceFrame(s, "phone-001", { holdable: false, frameType: "event" }).frame);
    expect(phone.errors()).toHaveLength(25);
  });

  it("per-device byte budget applies independently of frame count", async () => {
    const h = new RelayHarness({
      limits: { rate: { ...DEFAULT_LIMITS.rate, deviceBytes: { ratePerSec: 1024, burst: 4096 } } },
    });
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    await phone.send(deviceFrame(s, "phone-001", { holdable: false, frameType: "event", padding: 1000 }).frame);
    await phone.send(deviceFrame(s, "phone-001", { holdable: false, frameType: "event", padding: 1000 }).frame);
    await phone.send(deviceFrame(s, "phone-001", { holdable: false, frameType: "event", padding: 1000 }).frame);
    expect(phone.errors().map((e) => e.code)).toContain("RATE_LIMITED");
  });

  it("holdable frames have their own stricter budget", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    const burst = DEFAULT_LIMITS.rate.deviceHoldable.burst;
    for (let i = 0; i < burst + 3; i += 1) await phone.send(deviceFrame(s, "phone-001").frame);
    expect(phone.controls("hold.receipt")).toHaveLength(burst);
    expect(phone.errors()).toHaveLength(3);
    expect(phone.errors()[0]?.ref).toMatchObject({ frameType: "command" });
  });

  it("the per-host queue-depth cap (1,000 held frames) refuses honestly with QUEUE_FULL", async () => {
    const h = new RelayHarness({
      limits: { rate: { ...DEFAULT_LIMITS.rate, deviceHoldable: { ratePerSec: 10_000, burst: 10_000 } } },
    });
    const s = await startHost(h);
    const deviceIds = ["phone-001", "phone-002", "phone-003"];
    for (const id of deviceIds) await registerDevice(s, id);
    await s.host.close();
    const phones = await Promise.all(deviceIds.map((id) => connectDevice(s, id)));
    let sent = 0;
    for (let i = 0; i < 1005; i += 1) {
      const index = i % 3;
      await phones[index]!.send(deviceFrame(s, deviceIds[index]!, { padding: 4 }).frame);
      sent += 1;
      if (i % 90 === 89) await h.advance(1_000); // stay under the per-device frame budget
    }
    const held = h.heldRows(s.hostId).filter((r) => r.state === "held");
    expect(held).toHaveLength(DEFAULT_LIMITS.maxHeldFramesPerHost);
    const fullErrors = phones.flatMap((p) => p.errors()).filter((e) => e.code === "QUEUE_FULL");
    expect(fullErrors).toHaveLength(sent - DEFAULT_LIMITS.maxHeldFramesPerHost);
  });

  it("per-host connection caps refuse with CONNECTION_LIMIT", async () => {
    const h = new RelayHarness({ limits: { maxSocketsPerDevice: 2 } });
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await connectDevice(s, "phone-001");
    await connectDevice(s, "phone-001");
    const third = await h.connect({ role: "device", hostId: s.hostId, key: s.devices.get("phone-001")!, deviceId: "phone-001" });
    expect(third).toMatchObject({ ok: false, status: 429, code: "CONNECTION_LIMIT" });
  });

  it("malformed envelopes and control messages get typed errors", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const phone = await connectDevice(s, "phone-001");
    await phone.send(new Uint8Array([1, 2, 3, 4, 5, 6]));
    await phone.send("{not json");
    await phone.send(JSON.stringify({ t: "allowlist.sync", generation: 1, devices: [] })); // host-only
    await phone.send("x".repeat(MAX_CONTROL_BYTES + 1));
    expect(phone.errors().map((e) => e.code)).toEqual(["MALFORMED_FRAME", "MALFORMED_CONTROL", "UNKNOWN_CONTROL", "CONTROL_TOO_LARGE"]);
  });
});
