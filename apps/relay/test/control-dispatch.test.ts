import { expect, it } from "vitest";
import type { HostControl, DeviceControl, RelayControl } from "@tamma/saqr-protocol/protocol";
import { RelayHarness } from "./harness/runtime.js";
import { startHost, registerDevice, connectDevice } from "./harness/scenario.js";

type Cases<C extends { t: string }> = {
  [K in C["t"]]: { input: Extract<C, { t: K }>; response: Partial<RelayControl> };
};
const handle = "audit-invitation-1";
const hostCases = {
  "hold.sync": { input: { t: "hold.sync" }, response: { t: "hold.flush", count: 0 } },
  ack: { input: { t: "ack", acks: [] }, response: { t: "ack.result", delivered: 0, unknown: 0 } },
  "allowlist.sync": { input: { t: "allowlist.sync", generation: 1, devices: [] }, response: { t: "allowlist.ok", generation: 1, devices: 0 } },
  "allowlist.revoke": { input: { t: "allowlist.revoke", deviceId: "device-001" }, response: { t: "allowlist.ok", revoked: 1 } },
  "pairing.open": { input: { t: "pairing.open", pairingHandle: handle, ttlMs: 60_000 }, response: { t: "pairing.ok", state: "open" } },
  "pairing.approve": { input: { t: "pairing.approve", pairingHandle: handle, deviceId: "device-001", jkt: "a".repeat(43) }, response: { t: "error", code: "PAIRING_UNAVAILABLE" } },
  "pairing.close": { input: { t: "pairing.close", pairingHandle: handle }, response: { t: "pairing.ok", state: "closed" } },
  "wake.register": { input: { t: "wake.register", endpointRef: "test:device", wakeCode: "test_wake" }, response: { t: "wake.ok", registered: true } },
  "wake.clear": { input: { t: "wake.clear" }, response: { t: "wake.ok", registered: false } },
  "diag.query": { input: { t: "diag.query" }, response: { t: "diag" } },
} satisfies Cases<HostControl>;

const deviceCases = {
  "hold.query": { input: { t: "hold.query" }, response: { t: "hold.states", items: [], nextCursor: null } },
  "receipt.ack": { input: { t: "receipt.ack", dedupeKeys: [] }, response: { t: "receipt.ok", acked: 0 } },
} satisfies Cases<DeviceControl>;

it.each(Object.values(hostCases))("dispatches host control $input.t", async ({ input, response }) => {
  const { host } = await startHost(new RelayHarness());
  host.clear();
  await host.sendControl(input);
  expect(host.lastControl(response.t)).toMatchObject(response);
});

it.each(Object.values(deviceCases))("dispatches device control $input.t", async ({ input, response }) => {
  const s = await startHost(new RelayHarness());
  await registerDevice(s, "device-001");
  const device = await connectDevice(s, "device-001");
  await device.sendControl(input);
  expect(device.lastControl(response.t)).toMatchObject(response);
});
