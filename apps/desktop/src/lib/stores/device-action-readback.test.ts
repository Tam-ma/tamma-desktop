import { expect, it, vi } from "vitest";
import { DaemonStore } from "./daemon.svelte";
import { normalizeDeviceList, normalizePendingList } from "../devices/model";

it.each([false, true])("keeps the successful approval when refreshing the two device lists fails (code supplied: %s)", async withCode => {
  const store = new DaemonStore();
  store.state.pendingPairings = normalizePendingList([
    { requestId: "request", deviceId: "first" }, { requestId: "other", deviceId: "second" },
  ]);
  const request = vi.spyOn(store, "request").mockResolvedValueOnce({ approved: true }).mockRejectedValue(new Error("Read unavailable"));
  expect(await store.approveDevicePairing("request", withCode ? "TEST" : undefined)).toEqual({ approved: true });
  expect(request.mock.calls[0]).toEqual(["daemon_call", { op: { op: "device_pair_approve", request_id: "request", ...(withCode ? { sas: "TEST" } : {}) } }]);
  expect(store.pendingPairingCount).toBe(1);
  expect(store.state.pendingPairings[0]?.deviceId).toBe("second");
});

it.each([true, false])("keeps the confirmed revocation if a device refresh is unavailable (device cached: %s)", async cached => {
  const store = new DaemonStore();
  store.state.pairedDevices = normalizeDeviceList([{ deviceId: "other" }, ...(cached ? [{ deviceId: "old", pushEnabled: true, activeSessions: 2 }] : [])]);
  vi.spyOn(store, "request").mockResolvedValueOnce({ revoked: true }).mockRejectedValueOnce("Read unavailable");
  expect(await store.revokeDevice("old")).toEqual({ revoked: true });
  expect(store.activeDevices.map(d => d.deviceId)).toEqual(["other"]);
  if (cached) expect(store.revokedDevices).toMatchObject([{ deviceId: "old", revokedAt: expect.any(Number), pushEnabled: false, activeSessions: 0 }]);
  else expect(store.revokedDevices).toEqual([]);
});

it.each(["  Lab  ", " "])("preserves a confirmed peer completion if the list refresh later fails", async label => {
  const store = new DaemonStore();
  const request = vi.spyOn(store, "request").mockResolvedValueOnce({ paired: true }).mockRejectedValueOnce("Read unavailable");
  expect(await store.completeComputerPeer("fixture", "TEST", label)).toEqual({ paired: true });
  expect(request.mock.calls[0]).toEqual(["daemon_call", { op: { op: "device_peer_complete", pairing_id: "fixture", sas: "TEST", ...(label.trim() ? { label: "Lab" } : {}) } }]);
});
