import { describe, expect, it } from "vitest";
import { handleEffect } from "../app-effects";
import type { StoredEvent } from "../ipc/types";
import { DaemonStore } from "../stores/daemon.svelte";
import { applyStoredEvents, PROJECTED_TYPES } from "../stores/projection";
import { initialDaemonState, type Effect } from "../stores/reducer";
import { UiStore } from "../stores/ui.svelte";
import {
  DEFAULT_REMOTE_TRANSPORT_SETTINGS,
  extractRemoteTransportSettings,
  formatCountdown,
  formatPlatform,
  formatSasChars,
  normalizeDeviceList,
  normalizePairingInvitation,
  normalizePendingList,
  normalizeRemoteStatus,
  sortDevices,
  validateRelayUrl,
} from "./model";
import { QrCode } from "./qrcodegen";

let seq = 0;
function storedEvent(type: string, payload: Record<string, unknown>, tags: { key: string; value: string }[] = []): StoredEvent {
  seq += 1;
  return {
    seq: String(seq),
    event_id: `ev-dev-${seq}`,
    type,
    schema_version: 1,
    recorded_at: "2026-11-30T10:00:00Z",
    correlation_id: `corr-${seq}`,
    payload,
    tags,
  };
}

describe("QR code encoder (Project Nayuki)", () => {
  it("encodes a tamma://pair URI into a valid QR matrix with finder patterns", () => {
    const uri =
      "tamma://pair?v=1&host=host_0123456789abcdef&hfp=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&nfp=BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB&inv=inv_0123456789abcdefghij&exp=1800000300000&r=lan%3Aws%3A%2F%2F192.168.1.3%3A47321%2Fsaqr";
    const qr = QrCode.encodeText(uri, QrCode.Ecc.MEDIUM);
    expect(qr.size).toBeGreaterThanOrEqual(21);
    expect(qr.size % 4).toBe(1);
    // Top-left 7x7 finder pattern outer ring is dark, inner 5x5 ring is light, center 3x3 is dark.
    expect(qr.getModule(0, 0)).toBe(true);
    expect(qr.getModule(6, 0)).toBe(true);
    expect(qr.getModule(0, 6)).toBe(true);
    expect(qr.getModule(1, 1)).toBe(false);
    expect(qr.getModule(3, 3)).toBe(true);
    // Top-right and bottom-left finder corners.
    expect(qr.getModule(qr.size - 1, 0)).toBe(true);
    expect(qr.getModule(0, qr.size - 1)).toBe(true);
  });
});

describe("mobile device model & normalizers", () => {
  it("normalizes device.list, device.pair.pending, device.pair.start, and remote.status", () => {
    const devices = normalizeDeviceList({
      devices: [
        {
          deviceId: "dev-1",
          label: "Mahmoud's iPhone",
          platform: "ios",
          jkt: "jkt-1234567890",
          noiseFingerprint: "nfp-1",
          generation: 2,
          status: "active",
          approvedAt: 1_800_000_000_000,
          revokedAt: null,
          lastSeenAt: 1_800_000_120_000,
          envelopeEpoch: 1,
          pushEnabled: true,
          repairRequired: false,
          activeSessions: 1,
        },
        { bad: true },
      ],
    });
    expect(devices).toHaveLength(1);
    expect(devices[0]).toMatchObject({
      deviceId: "dev-1",
      label: "Mahmoud's iPhone",
      platform: "ios",
      status: "active",
      activeSessions: 1,
    });

    const pending = normalizePendingList({
      pending: [
        {
          requestId: "req-1",
          deviceId: "dev-2",
          label: "Pixel 9",
          platform: "android",
          jktPrefix: "abcd1234",
          sas: "7K2M",
          expiresAt: 1_800_000_300_000,
          requestedAt: 1_800_000_000_000,
        },
      ],
    });
    expect(pending).toHaveLength(1);
    expect(pending[0]?.sas).toBe("7K2M");

    const inv = normalizePairingInvitation({
      invitationId: "inv-1",
      uri: "tamma://pair?v=1&host=h&hfp=a&nfp=b&inv=c&exp=1800000300000",
      expiresAt: 1_800_000_300_000,
      ttlMs: 300_000,
      hostId: "host-1",
      signingFingerprint: "sfp",
      noiseFingerprint: "nfp",
    });
    expect(inv?.invitationId).toBe("inv-1");
    expect(normalizePairingInvitation({ missing: true })).toBeNull();

    const status = normalizeRemoteStatus({
      protocol: 1,
      hostId: "host-1",
      signingFingerprint: "sfp",
      noiseFingerprint: "nfp",
      routes: [{ kind: "lan", address: "ws://192.168.1.3:47321/saqr", healthy: true, latencyMs: 4, lastProbeMs: 100 }],
      activeRoute: "lan",
      routeGeneration: 3,
      sessions: 1,
      devices: { active: 1, revoked: 0, repairRequired: 0, pending: 0 },
      remotePty: false,
    });
    expect(status?.activeRoute).toBe("lan");
    expect(status?.routes[0]?.healthy).toBe(true);
  });

  it("extracts remote.lan.enabled, remote.relay.enabled, and remote.relay.url from remote.config.get and config.resolve", () => {
    expect(extractRemoteTransportSettings({})).toEqual(DEFAULT_REMOTE_TRANSPORT_SETTINGS);
    expect(
      extractRemoteTransportSettings({
        lan: { enabled: true, bind: "0.0.0.0", port: 47321 },
        relay: { enabled: false, url: "https://tamma-relay.tamma.workers.dev" },
      }),
    ).toEqual({
      lanEnabled: true,
      lanBind: "0.0.0.0",
      lanPort: 47321,
      relayEnabled: false,
      relayUrl: "https://tamma-relay.tamma.workers.dev",
    });
    expect(
      extractRemoteTransportSettings({
        value: {
          remote: {
            lan: { enabled: true },
            relay: { enabled: true, url: "https://relay.example.dev" },
          },
        },
      }),
    ).toEqual({
      lanEnabled: true,
      relayEnabled: true,
      relayUrl: "https://relay.example.dev",
    });
  });

  it("validates relay URLs and formats countdown, platform, SAS, and sort order", () => {
    expect(validateRelayUrl("")).toEqual({ ok: true, normalized: "" });
    expect(validateRelayUrl("  https://tamma-relay.tamma.workers.dev  ")).toEqual({
      ok: true,
      normalized: "https://tamma-relay.tamma.workers.dev",
    });
    expect(validateRelayUrl("wss://relay.example.dev/v1")).toEqual({
      ok: true,
      normalized: "wss://relay.example.dev/v1",
    });
    expect(validateRelayUrl("http://insecure.example")).toEqual({ ok: false, reason: "scheme" });
    expect(validateRelayUrl("https://bad url.dev")).toEqual({ ok: false, reason: "whitespace" });

    expect(formatCountdown(1000 + 300_000, 1000)).toBe("5:00");
    expect(formatCountdown(1000 + 61_200, 1000)).toBe("1:02");
    expect(formatCountdown(1000, 5000)).toBe("0:00");

    expect(formatPlatform("ios")).toBe("iOS");
    expect(formatPlatform("android")).toBe("Android");
    expect(formatSasChars("7k2m")).toEqual(["7", "K", "2", "M"]);

    const sorted = sortDevices([
      {
        deviceId: "rev",
        label: "Old",
        platform: "ios",
        jkt: "",
        noiseFingerprint: "",
        generation: 2,
        status: "revoked",
        approvedAt: 200,
        revokedAt: 300,
        lastSeenAt: null,
        envelopeEpoch: 1,
        pushEnabled: false,
        repairRequired: false,
        activeSessions: 0,
      },
      {
        deviceId: "idle",
        label: "Idle",
        platform: "android",
        jkt: "",
        noiseFingerprint: "",
        generation: 1,
        status: "active",
        approvedAt: 100,
        revokedAt: null,
        lastSeenAt: null,
        envelopeEpoch: 1,
        pushEnabled: true,
        repairRequired: false,
        activeSessions: 0,
      },
      {
        deviceId: "live",
        label: "Live",
        platform: "ios",
        jkt: "",
        noiseFingerprint: "",
        generation: 1,
        status: "active",
        approvedAt: 50,
        revokedAt: null,
        lastSeenAt: 150,
        envelopeEpoch: 1,
        pushEnabled: true,
        repairRequired: false,
        activeSessions: 1,
      },
    ]);
    expect(sorted.map((d) => d.deviceId)).toEqual(["live", "idle", "rev"]);
  });
});

describe("DEVICE.* and REMOTE.* event projection", () => {
  it("projects pairing requested → approved → session started → revoked → restored lifecycle", () => {
    for (const type of [
      "DEVICE.PAIRING.REQUESTED",
      "DEVICE.PAIRING.APPROVED",
      "DEVICE.PAIRING.REJECTED",
      "DEVICE.PAIRING.EXPIRED",
      "DEVICE.SESSION.STARTED",
      "DEVICE.ACCESS.REVOKED",
      "DEVICE.ACCESS.RESTORED",
      "REMOTE.ROUTE.SELECTED",
    ]) {
      expect(PROJECTED_TYPES).toContain(type);
    }

    seq = 0;
    const state = initialDaemonState();
    const effects: Effect[] = [];

    applyStoredEvents(
      state,
      [
        storedEvent("DEVICE.PAIRING.REQUESTED", {
          device_id: "dev-iphone",
          status: "pending",
          requestId: "req-1",
          label: "iPhone 16 Pro",
          platform: "ios",
          jktPrefix: "a1b2c3d4",
          requestedAt: 10_000,
        }),
      ],
      false,
      effects,
    );

    expect(state.pendingPairings).toHaveLength(1);
    expect(state.pendingPairings[0]).toMatchObject({
      requestId: "req-1",
      deviceId: "dev-iphone",
      label: "iPhone 16 Pro",
      platform: "ios",
      sas: null,
    });
    expect(effects).toContainEqual({
      type: "device_pairing_requested",
      requestId: "req-1",
      deviceId: "dev-iphone",
    });

    applyStoredEvents(
      state,
      [
        storedEvent("DEVICE.PAIRING.APPROVED", {
          device_id: "dev-iphone",
          status: "active",
          label: "iPhone 16 Pro",
          platform: "ios",
          jkt: "a1b2c3d4e5f6",
          noiseFingerprint: "nfp-iphone",
          generation: 1,
          approvedAt: 12_000,
        }),
        storedEvent("DEVICE.SESSION.STARTED", {
          device_id: "dev-iphone",
          status: "active",
          generation: 1,
          lastSessionAt: 15_000,
        }),
      ],
      false,
      effects,
    );

    expect(state.pendingPairings).toHaveLength(0);
    expect(state.pairedDevices).toHaveLength(1);
    expect(state.pairedDevices[0]).toMatchObject({
      deviceId: "dev-iphone",
      status: "active",
      approvedAt: 12_000,
      lastSeenAt: 15_000,
      activeSessions: 1,
    });

    applyStoredEvents(
      state,
      [
        storedEvent("DEVICE.ACCESS.REVOKED", {
          device_id: "dev-iphone",
          status: "revoked",
          revokedAt: 20_000,
          generation: 2,
        }),
      ],
      false,
      effects,
    );

    expect(state.pairedDevices[0]).toMatchObject({
      status: "revoked",
      revokedAt: 20_000,
      generation: 2,
      activeSessions: 0,
    });

    applyStoredEvents(
      state,
      [
        storedEvent("DEVICE.ACCESS.RESTORED", {
          device_id: "dev-iphone",
          status: "repair_required",
          generation: 3,
        }),
      ],
      false,
      effects,
    );
    expect(state.pairedDevices[0]).toMatchObject({
      status: "repair_required",
      repairRequired: true,
      generation: 3,
    });

    // Reject & expire remove pending requests cleanly.
    applyStoredEvents(
      state,
      [
        storedEvent("DEVICE.PAIRING.REQUESTED", {
          device_id: "dev-2",
          requestId: "req-2",
          label: "Pixel",
          platform: "android",
          jktPrefix: "11223344",
          requestedAt: 25_000,
        }),
        storedEvent("DEVICE.PAIRING.REJECTED", {
          device_id: "dev-2",
          requestId: "req-2",
          status: "rejected",
          reason: "host",
        }),
      ],
      false,
      effects,
    );
    expect(state.pendingPairings).toHaveLength(0);
  });

  it("routes the `pair` deep link to Settings → Devices and launches pairing without placeholder copy", () => {
    const store = new DaemonStore();
    const uiStore = new UiStore(null);
    uiStore.view = "orc";

    handleEffect(
      { type: "route", route: { route: "pair", sessionId: "ps_99" }, requiresConfirmation: false },
      store,
      uiStore,
    );

    expect(uiStore.view).toBe("preferences");
    expect(uiStore.settingsSection).toBe("devices");
    expect(uiStore.pairingLaunch?.sessionId).toBe("ps_99");
    expect(uiStore.notice).toBeNull();
  });
});
