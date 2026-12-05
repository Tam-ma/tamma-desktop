import { expect, it, vi } from "vitest";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, deviceFrame, registerDevice, startHost } from "./harness/scenario.js";

it("returns command-specific errors without replacing the working allowlist", async () => {
  const s = await startHost(new RelayHarness());
  await registerDevice(s, "device_01");
  for (const command of [
    { t: "ack", acks: [{}] }, { t: "allowlist.sync", generation: 2, devices: [{}] },
    { t: "allowlist.revoke", deviceId: "" }, { t: "pairing.approve", jkt: "" }, { t: "pairing.close" },
  ]) {
    await s.host.sendControl(command);
    expect(s.host.errors().at(-1)?.code).toBe("MALFORMED_CONTROL");
  }
  for (const raw of ["null", "[]", '{"t":1}']) {
    await s.host.send(raw);
    expect(s.host.errors().at(-1)?.code).toBe("MALFORMED_CONTROL");
  }
  await s.host.sendControl({ t: "unrecognized" });
  expect(s.host.errors().at(-1)?.code).toBe("UNKNOWN_CONTROL");
  const phone = await connectDevice(s, "device_01");
  for (const command of [{ t: "hold.query", limit: 0 }, { t: "receipt.ack", dedupeKeys: [3] }]) {
    await phone.sendControl(command);
    expect(phone.errors().at(-1)?.code).toBe("MALFORMED_CONTROL");
  }
  await phone.send(deviceFrame(s, "device_01", { holdable: false, frameType: "pairing" }).frame);
  expect(phone.errors().at(-1)?.code).toBe("FRAME_TYPE_NOT_ALLOWED");
});

it("keeps an open invitation when a duplicate or excess pairing intent is refused", async () => {
  const s = await startHost(new RelayHarness({ limits: { maxOpenPairingIntents: 1 } }));
  const open = { t: "pairing.open", pairingHandle: "invitation_00000001", ttlMs: 1000 };
  await s.host.sendControl(open);
  expect(s.host.lastControl("pairing.ok").state).toBe("open");
  for (const handle of [open.pairingHandle, "invitation_00000002"]) {
    await s.host.sendControl({ ...open, pairingHandle: handle });
    expect(s.host.errors().at(-1)?.code).toBe("PAIRING_UNAVAILABLE");
  }
});

it("reports an offline device and counts a failed live socket write", async () => {
  const s = await startHost(new RelayHarness());
  await registerDevice(s, "device_01");
  const frame = deviceFrame(s, "device_01", { holdable: false, frameType: "response" }).frame;
  await s.host.send(frame);
  expect(s.host.errors().at(-1)?.code).toBe("DEVICE_OFFLINE");
  const phone = await connectDevice(s, "device_01");
  vi.spyOn(phone.server, "send").mockImplementationOnce(() => { throw new Error("socket unavailable"); });
  await s.host.send(frame);
  await s.host.sendControl({ t: "diag.query" });
  expect(s.host.lastControl("diag").counters.send_failures).toBe(1);
  expect(phone.frames()).toEqual([]);
});

it.each(["missing", "obsolete", "unreadable"])("closes a socket with a %s attachment on wake", async kind => {
  const h = new RelayHarness();
  const { host } = await startHost(h);
  if (kind === "unreadable") vi.spyOn(host.server, "deserializeAttachment").mockImplementation(() => { throw new Error("invalid attachment"); });
  else host.server.serializeAttachment(kind === "obsolete" ? { r: "obsolete" } : null);
  h.hibernate();
  await host.sendControl({ t: "diag.query" });
  expect(host.closed?.reason).toBe("INTERNAL");
  expect(host.controls("diag")).toEqual([]);
});

it("rekeys an existing slot at capacity and grants the matching pairing socket only", async () => {
  const { makeKey } = await import("./harness/keys.js");
  const s = await startHost(new RelayHarness({ limits: { maxAllowlistDevices: 1 } }));
  await registerDevice(s, "device_01");
  const pairingHandle = "capacity_invitation";
  await s.host.sendControl({ t: "pairing.open", pairingHandle, ttlMs: 60000 });
  const key = await makeKey();
  const options = { hostId: s.hostId, role: "pairing", key, pairingHandle } as const;
  const accepted = await s.harness.mustConnect(options);
  const other = await s.harness.mustConnect({ ...options, key: await makeKey() });
  const approve = { t: "pairing.approve", pairingHandle, jkt: key.jkt };
  await s.host.sendControl({ ...approve, deviceId: "device_02" });
  expect(s.host.errors().at(-1)?.code).toBe("CONNECTION_LIMIT");
  await s.host.sendControl({ ...approve, deviceId: "device_01" });
  expect(accepted.lastControl("pairing.approved").deviceId).toBe("device_01");
  expect(other.controls("pairing.approved")).toEqual([]);
  expect((await s.harness.mustConnect({ role: "device", hostId: s.hostId, key, deviceId: "device_01" })).open).toBe(true);
});

it("rejects reused host and pairing proof IDs without replacing the first socket", async () => {
  const { makeKey } = await import("./harness/keys.js");
  const h = new RelayHarness();
  const key = await makeKey();
  const hostOpts = { hostId: key.jkt, role: "host", key, proofOverrides: { jti: "host-proof-1" } } as const;
  const host = await h.mustConnect(hostOpts);
  expect(await h.connect(hostOpts)).toMatchObject({ code: "DPOP_REPLAYED" });
  expect(host.open).toBe(true);
  const pairingHandle = "single_invitation_1";
  await host.sendControl({ t: "pairing.open", pairingHandle, ttlMs: 60000 });
  const phoneOpts = { role: "pairing", hostId: key.jkt, key: await makeKey(), pairingHandle, proofOverrides: { jti: "pairing-proof-1" } } as const;
  const phone = await h.mustConnect(phoneOpts);
  expect(await h.connect(phoneOpts)).toMatchObject({ code: "DPOP_REPLAYED" });
  expect(phone.open).toBe(true);
});

it("rejects a resumed pairing socket whose invitation metadata is missing", async () => {
  const { makeKey } = await import("./harness/keys.js");
  const h = new RelayHarness();
  const s = await startHost(h);
  const pairingHandle = "resume_invitation";
  await s.host.sendControl({ t: "pairing.open", pairingHandle, ttlMs: 60000 });
  const socket = await h.mustConnect({ role: "pairing", hostId: s.hostId, key: await makeKey(), pairingHandle });
  socket.server.serializeAttachment({ r: "pairing" });
  h.hibernate();
  await socket.sendControl({ t: "diag.query" });
  expect(socket.closed?.reason).toBe("PAIRING_UNAVAILABLE");
  expect(socket.controls("diag")).toEqual([]);
});

it("logs a close without an attachment and leaves other connected devices open", async () => {
  const h = new RelayHarness();
  const s = await startHost(h);
  await registerDevice(s, "device_01");
  const phone = await connectDevice(s, "device_01");
  s.host.server.serializeAttachment(null);
  await s.host.close();
  expect(h.logs.at(-1)).toEqual({ event: "socket.closed", fields: { closeCode: 1000 } });
  expect(phone.open).toBe(true);
});

it("rotates the registry key without recording refused frames when the old queue was empty", async () => {
  const { makeKey } = await import("./harness/keys.js");
  const h = new RelayHarness();
  const s = await startHost(h);
  await registerDevice(s, "device_01");
  const old = await connectDevice(s, "device_01");
  await registerDevice(s, "device_01", await makeKey());
  expect(old.open).toBe(false);
  expect((await connectDevice(s, "device_01")).open).toBe(true);
  await s.host.sendControl({ t: "diag.query" });
  expect(s.host.lastControl("diag").counters.frames_refused ?? 0).toBe(0);
});
