import { expect, it } from "vitest";
import { CLOSE_CODES } from "@tamma/saqr-protocol/protocol";
import worker from "../src/worker.js";
import { makeKey } from "./harness/keys.js";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, deviceFrame, reconnectHost, registerDevice, startHost } from "./harness/scenario.js";

it("closes an errored socket and reports the failure to a reconnected host", async () => {
  const h = new RelayHarness();
  const s = await startHost(h);
  await h.instanceFor(s.host.slot).webSocketError(s.host.server, new Error("socket gone"));
  expect(s.host.closed).toEqual({ code: CLOSE_CODES.INTERNAL, reason: "INTERNAL" });
  await reconnectHost(s);
  await s.host.sendControl({ t: "diag.query" });
  expect(s.host.lastControl("diag").counters.socket_errors).toBe(1);
});

it("consumes a cancelled pairing intent across hibernation", async () => {
  const h = new RelayHarness();
  const s = await startHost(h);
  const pairingHandle = "closed-invitation";
  await s.host.sendControl({ t: "pairing.open", pairingHandle, ttlMs: 60_000 });
  const params = { role: "pairing", hostId: s.hostId, key: await makeKey(), pairingHandle } as const;
  const provisional = await h.mustConnect(params);
  await s.host.sendControl({ t: "pairing.close", pairingHandle });
  expect(provisional.closed?.code).toBe(CLOSE_CODES.PAIRING_CLOSED);
  h.hibernate();
  expect(await h.connect(params)).toMatchObject({ ok: false, code: "PAIRING_UNAVAILABLE" });
});

it("keeps a cleared wake route disabled after hibernation while holding the frame", async () => {
  const h = new RelayHarness();
  const s = await startHost(h);
  await registerDevice(s, "device-001");
  await s.host.sendControl({ t: "wake.register", endpointRef: "test:device", wakeCode: "test_wake" });
  expect(s.host.lastControl("wake.ok").registered).toBe(true);
  await s.host.sendControl({ t: "wake.clear" });
  await s.host.close();
  h.hibernate();
  const phone = await connectDevice(s, "device-001");
  await phone.send(deviceFrame(s, "device-001").frame);
  expect(phone.lastControl("hold.receipt").state).toBe("held");
  expect(h.wakes).toHaveLength(0);
});

it("serves the relay privacy statement from the deployable entry", async () => {
  const h = new RelayHarness();
  const response = await worker.fetch(new Request(h.origin + "/v1/privacy"), h.env);
  expect(response.status).toBe(200);
  expect(await response.text()).toContain("relay");
});
