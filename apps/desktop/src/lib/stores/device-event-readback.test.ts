import { expect, it } from "vitest";
import { normalizeRemoteStatus } from "../devices/model";
import type { StoredEvent } from "../ipc/types";
import { DaemonStore } from "./daemon.svelte";
import { projectStoredEvent } from "./projection";
import type { Effect } from "./reducer";

function desktop() {
  const store = new DaemonStore();
  const effects: Effect[] = [];
  let seq = 0;
  function append(type: string, payload: Record<string, unknown>) {
    seq++;
    const event: StoredEvent = { seq: String(seq), event_id: String(seq), recorded_at: "2026-01-01T00:00:00Z",
      schema_version: 1, tags: [], correlation_id: "device-lifecycle", type, payload };
    projectStoredEvent(store.state, event, effects);
  }
  return { store, append, effects };
}

it("refreshes the existing pairing row on redelivery and removes only its request on approval", () => {
  const { store, append, effects } = desktop();
  const request = { deviceId: "laptop", requestId: "request", label: "Work laptop", platform: "desktop" };
  append("DEVICE.PAIRING.REQUESTED", { ...request, jktPrefix: "old", expiresAt: 125 });
  append("DEVICE.PAIRING.REQUESTED", { ...request, jktPrefix: "new", expiresAt: 150, sas: "EXAMPLE" });
  append("DEVICE.PAIRING.REQUESTED", request);
  append("DEVICE.PAIRING.REQUESTED", { deviceId: "other", requestId: "other-pair" });
  expect(store.state.pendingPairings).toHaveLength(2);
  expect(store.state.pendingPairings[0]).toMatchObject({ ...request, expiresAt: 150, sas: "EXAMPLE", jktPrefix: "new" });
  expect(effects.at(-1)).toMatchObject({ type: "device_pairing_requested", requestId: "other-pair" });
  append("DEVICE.PAIRING.APPROVED", { deviceId: "laptop", label: "Work laptop", generation: 4, approvedAt: 123 });
  expect(store.state.pendingPairings.map(r => r.requestId)).toEqual(["other-pair"]);
  expect(store.activeDevices).toMatchObject([{ deviceId: "laptop", label: "Work laptop", generation: 4, approvedAt: 123 }]);
});

it("moves a known device through session start, revocation, repair and approval", () => {
  const { store, append } = desktop();
  const device = { deviceId: "desk" };
  append("DEVICE.PAIRING.APPROVED", { ...device, label: "Desk", platform: "desktop", jkt: "first", noiseFingerprint: "display", generation: 4 });
  append("DEVICE.SESSION.STARTED", { ...device, lastSessionAt: 40, generation: 5 });
  append("DEVICE.SESSION.STARTED", { ...device, lastSessionAt: 15 });
  expect(store.activeDevices[0]).toMatchObject({ generation: 5, lastSeenAt: 40, activeSessions: 1 });
  append("DEVICE.ACCESS.REVOKED", { ...device, revokedAt: 60, generation: 6 });
  expect(store.revokedDevices[0]).toMatchObject({ generation: 6, activeSessions: 0, pushEnabled: false, revokedAt: 60 });
  expect(store.activeDevices).toHaveLength(0);
  append("DEVICE.ACCESS.RESTORED", { ...device, status: "repair_required" });
  expect(store.activeDevices[0]).toMatchObject({ status: "repair_required", repairRequired: true, generation: 6 });
  append("DEVICE.ACCESS.RESTORED", { ...device, status: "active", generation: 7 });
  expect(store.activeDevices[0]?.revokedAt).toBeNull();
  append("DEVICE.PAIRING.APPROVED", { ...device, label: "Office", platform: "desktop", generation: 8 });
  expect(store.activeDevices).toMatchObject([{ generation: 8, label: "Office", jkt: "first", noiseFingerprint: "display", pushEnabled: true, repairRequired: false }]);
  expect(store.revokedDevices).toEqual([]);
});

it("keeps the selected route and its generation when an older or partial route event arrives", () => {
  const { store, append } = desktop();
  store.state.remoteStatus = normalizeRemoteStatus({ hostId: "desk", activeRoute: "lan", routeGeneration: 5 });
  append("REMOTE.ROUTE.SELECTED", { kind: "relay", generation: 7 });
  expect(store.state.remoteStatus).toMatchObject({ activeRoute: "relay", routeGeneration: 7 });
  append("REMOTE.ROUTE.SELECTED", { generation: 2 });
  append("REMOTE.ROUTE.SELECTED", {});
  expect(store.state.remoteStatus).toMatchObject({ activeRoute: "relay", routeGeneration: 7 });
});

it("revokes an active device and drops its open pairing without dismissing another device", () => {
  const { store, append } = desktop();
  append("DEVICE.PAIRING.APPROVED", { deviceId: "desk", label: "Desk", generation: 1 });
  append("DEVICE.PAIRING.REQUESTED", { deviceId: "desk", requestId: "desk-new" });
  append("DEVICE.PAIRING.REQUESTED", { deviceId: "phone", requestId: "phone-new" });
  expect(store.pendingPairingCount).toBe(2);
  append("DEVICE.ACCESS.REVOKED", { deviceId: "desk", revokedAt: 50 });
  expect(store.pendingPairingCount).toBe(1);
  expect(store.state.pendingPairings[0]?.requestId).toBe("phone-new");
  expect(store.revokedDevices).toMatchObject([{ deviceId: "desk", revokedAt: 50, generation: 1 }]);
});
