import { expect, it, vi } from "vitest";
import { DEFAULT_LIMITS, HOLD_TTL_MS } from "@tamma/saqr-protocol/protocol";
import { RelayStore } from "@tamma/saqr-relay/storage";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, registerDevice, startHost, reconnectHost, deviceFrame } from "./harness/scenario.js";
import { makeFrame } from "./harness/frames.js";
import { makeKey } from "./harness/keys.js";

it.each([0, 1])("stops flushing after %i successful frames and retries the same ordered backlog", async successful => {
  const h = new RelayHarness();
  const s = await startHost(h);
  await registerDevice(s, "device_01");
  await s.host.close();
  const phone = await connectDevice(s, "device_01");
  const frames = [deviceFrame(s, "device_01").frame, deviceFrame(s, "device_01").frame];
  for (const frame of frames) await phone.send(frame);
  const host = await reconnectHost(s, { sync: false });
  const send = host.server.send.bind(host.server);
  let count = 0;
  const failure = vi.spyOn(host.server, "send").mockImplementation(msg => {
    if (typeof msg !== "string" && count++ === successful) throw new Error("send failed");
    send(msg);
  });
  await host.sendControl({ t: "hold.sync" });
  expect(host.frames()).toEqual(frames.slice(0, successful));
  failure.mockRestore();
  host.clear();
  await host.sendControl({ t: "hold.sync" });
  expect(host.frames()).toEqual(frames);
});

it("retries an undelivered expiry audit exactly once on a subsequent sync", async () => {
  const h = new RelayHarness();
  const s = await startHost(h);
  await registerDevice(s, "device_01");
  const phone = await connectDevice(s, "device_01");
  const { frame, commandId } = deviceFrame(s, "device_01");
  await phone.send(frame);
  const send = s.host.server.send.bind(s.host.server);
  const failure = vi.spyOn(s.host.server, "send").mockImplementation(msg => {
    if (typeof msg === "string" && JSON.parse(msg).t === "hold.expired") throw new Error("unavailable");
    send(msg);
  });
  await h.advance(HOLD_TTL_MS);
  expect(phone.lastControl("hold.receipt").state).toBe("expired");
  failure.mockRestore();
  await s.host.sendControl({ t: "hold.sync" });
  await s.host.sendControl({ t: "hold.sync" });
  expect(s.host.controls("hold.expired")).toHaveLength(1);
  expect(s.host.lastControl("hold.expired").items[0].dedupeKey).toBe(commandId);
});

it("preserves the dedupe key and nullable command id in held and refused receipts", async () => {
  const h = new RelayHarness({ limits: { maxHeldFramesPerDevice: 1 } });
  const s = await startHost(h);
  await registerDevice(s, "device_01");
  const phone = await connectDevice(s, "device_01");
  await s.host.close();
  const spec = { hostId: s.hostId, deviceId: "device_01", frameType: "webhook", holdable: true } as const;
  const store = new RelayStore(phone.slot.state.sql);
  for (const [dedupeKey, state] of [["webhook:1", "held"], ["webhook:2", "refused"]] as const) {
    await phone.send(makeFrame({ ...spec, dedupeKey }, new Uint8Array([2])));
    expect(phone.lastControl("hold.receipt")).toMatchObject({ dedupeKey, commandId: null, state });
  }
  expect(store.heldTotals("device_01").frames).toBe(1);
  expect(store.heldTotals("device_02").frames).toBe(0);
});

it("reports host offline to both live and connecting pairing clients", async () => {
  const h = new RelayHarness();
  const s = await startHost(h);
  const pairingHandle = "test_pairing_handle";
  const key = await makeKey();
  const options = { role: "pairing", key, hostId: s.hostId, pairingHandle } as const;
  await s.host.sendControl({ t: "pairing.open", pairingHandle, ttlMs: 60000 });
  const phone = await h.mustConnect(options);
  await phone.sendControl({ t: "diag.query" });
  expect(phone.errors().at(-1)?.code).toBe("UNKNOWN_CONTROL");
  await s.host.close();
  await phone.send(makeFrame({ hostId: s.hostId, deviceId: key.jkt, frameType: "pairing" }, new Uint8Array([1])));
  expect(phone.errors().at(-1)?.code).toBe("HOST_OFFLINE");
  expect(await h.connect(options)).toMatchObject({ ok: false, code: "HOST_OFFLINE" });
});

it("resumes handling host control requests after the reported rate-limit interval", async () => {
  const h = new RelayHarness({ limits: { rate: { ...DEFAULT_LIMITS.rate, hostFrames: { burst: 1, ratePerSec: 1 } } } });
  const s = await startHost(h);
  await s.host.sendControl({ t: "diag.query" });
  expect(s.host.errors().at(-1)).toMatchObject({ code: "RATE_LIMITED", retryAfterMs: 1000 });
  await h.advance(1000);
  await s.host.sendControl({ t: "diag.query" });
  expect(s.host.lastControl("diag").counters.frames_rate_limited).toBe(1);
});
