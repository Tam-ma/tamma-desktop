import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { defaultServerProfile } from "@tamma/document-contracts";
import { wireEffects } from "../../app-effects";
import type { DaemonOp } from "../../ipc/daemon-ops";
import type { ConnectionInfo, EventSink, Transport } from "../../ipc/transport";
import type { CommandArgs, CommandName, CommandResult, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import DevicesSettingsPanel from "../settings/DevicesSettingsPanel.svelte";
import SettingsView from "../settings/SettingsView.svelte";

/** Real-shape local test transport for Saqr RPCs + live DCB events (zero fake default devices). */
class SaqrTestTransport implements Transport {
  readonly name = "saqr-test";
  sink: EventSink | null = null;
  calls: { command: CommandName; args: unknown }[] = [];
  remoteConfig: { lanEnabled: boolean; relayEnabled: boolean; relayUrl: string } = {
    lanEnabled: false,
    relayEnabled: false,
    relayUrl: "",
  };
  devices: Record<string, unknown>[] = [];
  pending: Record<string, unknown>[] = [];
  activeRoute: "lan" | "tailscale" | "tunnel" | "relay" | null = null;
  pairSeq = 0;
  eventSeq = 0;
  nowMs = () => Date.now();

  async connect(): Promise<ConnectionInfo> {
    const p = defaultServerProfile({ capabilities: ["event.subscribe"] });
    return {
      source: "tammad",
      native: true,
      note: "saqr test daemon",
      daemonStatus: {
        connected: true,
        endpoint: "~/.tamma/daemon.sock",
        endpointPresent: true,
        reason: null,
        lifecycle: "ready",
        daemon: {
          name: "tammad",
          version: "0.1.1-test",
          protocol: "1.0",
          storeId: "store-test",
          head: "0",
          endpointSource: "default",
          pid: 1234,
          features: ["saqr", "config"],
        },
      },
      handshake: {
        outcome: "accepted",
        protocol: p.protocol,
        contracts: p.contracts,
        encoding: "json",
        maxFrameBytes: p.maxFrameBytes,
        capabilities: ["event.subscribe"],
        daemon: { version: "0.1.1-test", instanceId: "tammad-test" },
      },
    };
  }

  async subscribe(sink: EventSink) {
    this.sink = sink;
    return () => {
      this.sink = null;
    };
  }

  emitStored(type: string, payload: Record<string, unknown>, tags: { key: string; value: string }[] = []): void {
    this.eventSeq += 1;
    const ev: StoredEvent = {
      seq: String(this.eventSeq),
      event_id: `ev-${this.eventSeq}`,
      type,
      schema_version: 1,
      recorded_at: new Date(this.nowMs()).toISOString(),
      correlation_id: `corr-${this.eventSeq}`,
      payload,
      tags,
    };
    this.sink?.({ kind: "tammad.events", events: [ev], highWater: ev.seq, reset: false });
  }

  async request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>> {
    this.calls.push({ command, args });
    if (command !== "daemon_call") {
      return { commandId: "cmd-1", state: "committed" } as CommandResult<K>;
    }
    const op = (args as { op: DaemonOp }).op;
    switch (op.op) {
      case "remote_config_get":
        return {
          lan: { enabled: this.remoteConfig.lanEnabled, bind: "0.0.0.0", port: 47321 },
          relay: { enabled: this.remoteConfig.relayEnabled, url: this.remoteConfig.relayUrl },
        } as CommandResult<K>;
      case "remote_config_set":
        this.remoteConfig.lanEnabled = op.lan_enabled;
        this.remoteConfig.relayEnabled = op.relay_enabled;
        if (op.relay_url !== undefined) this.remoteConfig.relayUrl = op.relay_url;
        return {
          lan: { enabled: this.remoteConfig.lanEnabled, bind: op.lan_bind ?? "0.0.0.0", port: op.lan_port ?? 47321 },
          relay: { enabled: this.remoteConfig.relayEnabled, url: this.remoteConfig.relayUrl },
        } as CommandResult<K>;
      case "config_resolve":
        return {
          digest: "sha256:test",
          generation: 1,
          valid: true,
          diagnostics: [],
          layers: ["builtin", "local"],
          value: {
            remote: {
              lan: { enabled: this.remoteConfig.lanEnabled },
              relay: { enabled: this.remoteConfig.relayEnabled, url: this.remoteConfig.relayUrl },
            },
          },
        } as CommandResult<K>;
      case "config_set_local":
        if (op.path === "remote.lan.enabled" && typeof op.value === "boolean") {
          this.remoteConfig.lanEnabled = op.value;
        }
        if (op.path === "remote.relay.enabled" && typeof op.value === "boolean") {
          this.remoteConfig.relayEnabled = op.value;
        }
        if (op.path === "remote.relay.url" && typeof op.value === "string") {
          this.remoteConfig.relayUrl = op.value;
        }
        return { applied: true, scope: "local", generation: 2 } as CommandResult<K>;
      case "device_list":
        return { devices: structuredClone(this.devices) } as CommandResult<K>;
      case "device_pair_pending":
        return { pending: structuredClone(this.pending) } as CommandResult<K>;
      case "remote_status":
      case "saqr_status":
        return {
          protocol: 1,
          hostId: "host_0123456789abcdef",
          signingFingerprint: "A".repeat(43),
          noiseFingerprint: "B".repeat(43),
          routes: this.activeRoute
            ? [{ kind: this.activeRoute, address: "ws://192.168.1.3:47321/saqr", healthy: true, latencyMs: 3, lastProbeMs: this.nowMs() }]
            : [],
          activeRoute: this.activeRoute,
          routeGeneration: this.activeRoute ? 1 : 0,
          sessions: this.devices.filter((d) => d["status"] === "active" && Number(d["activeSessions"] ?? 0) > 0).length,
          devices: {
            active: this.devices.filter((d) => d["status"] === "active").length,
            revoked: this.devices.filter((d) => d["status"] === "revoked").length,
            repairRequired: 0,
            pending: this.pending.length,
          },
          remotePty: false,
        } as CommandResult<K>;
      case "device_pair_start": {
        this.pairSeq += 1;
        const now = this.nowMs();
        const expiresAt = now + 5 * 60_000;
        const uri = `tamma://pair?v=1&host=host_0123456789abcdef&hfp=${"A".repeat(43)}&nfp=${"B".repeat(43)}&inv=inv_${String(this.pairSeq).padStart(20, "0")}&exp=${expiresAt}`;
        return {
          invitationId: `inv-${this.pairSeq}`,
          uri,
          expiresAt,
          ttlMs: 300_000,
          hostId: "host_0123456789abcdef",
          signingFingerprint: "A".repeat(43),
          noiseFingerprint: "B".repeat(43),
          bundle: { v: 1, hostId: "host_0123456789abcdef", signingKey: "k1", noiseKey: "k2", signature: "sig" },
        } as CommandResult<K>;
      }
      case "device_pair_approve": {
        const idx = this.pending.findIndex((p) => p["requestId"] === op.request_id);
        const req = idx >= 0 ? this.pending.splice(idx, 1)[0]! : null;
        if (req) {
          const approvedAt = this.nowMs();
          this.devices.push({
            deviceId: req["deviceId"],
            label: req["label"],
            platform: req["platform"],
            jkt: "jkt-approved-1",
            noiseFingerprint: "nfp-approved-1",
            generation: 1,
            status: "active",
            approvedAt,
            revokedAt: null,
            lastSeenAt: null,
            envelopeEpoch: 1,
            pushEnabled: true,
            repairRequired: false,
            activeSessions: 0,
          });
          this.emitStored("DEVICE.PAIRING.APPROVED", {
            device_id: req["deviceId"],
            status: "active",
            label: req["label"],
            platform: req["platform"],
            jkt: "jkt-approved-1",
            noiseFingerprint: "nfp-approved-1",
            generation: 1,
            approvedAt,
          });
        }
        return { deviceId: req?.["deviceId"] ?? "unknown", status: "active", generation: 1 } as CommandResult<K>;
      }
      case "device_pair_reject": {
        const idx = this.pending.findIndex((p) => p["requestId"] === op.request_id);
        const req = idx >= 0 ? this.pending.splice(idx, 1)[0]! : null;
        if (req) {
          this.emitStored("DEVICE.PAIRING.REJECTED", {
            device_id: req["deviceId"],
            requestId: req["requestId"],
            status: "rejected",
            reason: "host",
          });
        }
        return { requestId: op.request_id, status: "rejected" } as CommandResult<K>;
      }
      case "device_revoke": {
        const dev = this.devices.find((d) => d["deviceId"] === op.device_id);
        if (dev) {
          dev["status"] = "revoked";
          dev["revokedAt"] = this.nowMs();
          dev["activeSessions"] = 0;
          this.emitStored("DEVICE.ACCESS.REVOKED", {
            device_id: op.device_id,
            status: "revoked",
            revokedAt: dev["revokedAt"],
            generation: 2,
          });
        }
        return { deviceId: op.device_id, status: "revoked", sessionsClosed: 0 } as CommandResult<K>;
      }
      case "device_peer_connect": {
        return {
          pairingId: "pair-comp-1",
          sas: "K7M2",
          remoteHostId: "host-studio-1",
          route: "ws://192.168.1.40:47321/saqr",
          expiresAt: this.nowMs() + 5 * 60_000,
        } as CommandResult<K>;
      }
      case "device_peer_complete": {
        const label = op.label ?? "Paired computer";
        const approvedAt = this.nowMs();
        this.devices.push({
          deviceId: "dev-mac-studio",
          label,
          platform: "macos",
          deviceKind: "desktop",
          peerRoute: "ws://192.168.1.40:47321/saqr",
          jkt: "jkt-studio-1",
          noiseFingerprint: "nfp-studio-1",
          generation: 1,
          status: "active",
          approvedAt,
          revokedAt: null,
          lastSeenAt: approvedAt,
          envelopeEpoch: 1,
          pushEnabled: true,
          repairRequired: false,
          activeSessions: 0,
        });
        return {
          deviceId: "dev-mac-studio",
          label,
          deviceKind: "desktop",
          status: "active",
        } as CommandResult<K>;
      }
      default:
        return {} as CommandResult<K>;
    }
  }

  close(): void {}
}

function daemonCallOps(transport: SaqrTestTransport): DaemonOp[] {
  return transport.calls
    .filter((c) => c.command === "daemon_call")
    .map((c) => (c.args as { op: DaemonOp }).op);
}

describe("Settings → Devices (mobile pairing UI)", () => {
  let transport: SaqrTestTransport;

  beforeEach(async () => {
    localStorage.clear();
    ui.load();
    ui.view = "preferences";
    ui.settingsSection = "devices";
    ui.clearPairingLaunch();
    daemon.stop();
    Object.assign(daemon.state, initialDaemonState());
    transport = new SaqrTestTransport();
    await daemon.start(transport);
  });

  afterEach(() => {
    vi.useRealTimers();
    daemon.stop();
    cleanup();
  });

  it("renders a real empty state with no fake devices and persists LAN/relay toggles via config_set_local", async () => {
    render(DevicesSettingsPanel);

    expect(await screen.findByTestId("devices-empty")).toBeInTheDocument();
    expect(screen.getByText("No paired phones yet")).toBeInTheDocument();
    expect(screen.queryByTestId("paired-device-row")).toBeNull();

    const lanSwitch = screen.getByRole("switch", { name: "Allow phones on local network" });
    const relaySwitch = screen.getByRole("switch", { name: "Use Tamma relay when away" });
    expect(lanSwitch).toHaveAttribute("aria-checked", "false");
    expect(relaySwitch).toHaveAttribute("aria-checked", "false");
    expect(screen.queryByTestId("relay-url-input")).toBeNull();

    await userEvent.click(lanSwitch);
    await waitFor(() => expect(lanSwitch).toHaveAttribute("aria-checked", "true"));

    await userEvent.click(relaySwitch);
    await waitFor(() => expect(relaySwitch).toHaveAttribute("aria-checked", "true"));

    const relayInput = await screen.findByTestId("relay-url-input");
    await userEvent.type(relayInput, "http://insecure.local");
    await userEvent.click(screen.getByTestId("relay-url-save-btn"));
    expect(await screen.findByTestId("devices-transport-error")).toHaveTextContent(/https:\/\/ or wss:\/\//);

    await userEvent.clear(relayInput);
    await userEvent.type(relayInput, "https://tamma-relay.tamma.workers.dev");
    await userEvent.click(screen.getByTestId("relay-url-save-btn"));
    await waitFor(() => expect(screen.getByTestId("devices-transport-status")).toHaveTextContent("Transport setting saved."));

    const setOps = daemonCallOps(transport).filter((op) => op.op === "remote_config_set");
    expect(setOps).toEqual([
      { op: "remote_config_set", lan_enabled: true, lan_bind: "0.0.0.0", lan_port: 47321, relay_enabled: false },
      { op: "remote_config_set", lan_enabled: true, lan_bind: "0.0.0.0", lan_port: 47321, relay_enabled: true },
      {
        op: "remote_config_set",
        lan_enabled: true,
        lan_bind: "0.0.0.0",
        lan_port: 47321,
        relay_enabled: true,
        relay_url: "https://tamma-relay.tamma.workers.dev",
      },
    ]);
  });

  it("starts pairing with QR + 5-min countdown, receives live DEVICE.PAIRING.REQUESTED → SAS → Approve → paired list → confirmed Revoke", async () => {
    render(DevicesSettingsPanel);
    await screen.findByTestId("devices-empty");

    // 1. Start pairing -> QR code SVG + 5-minute countdown.
    await userEvent.click(screen.getByTestId("pair-phone-btn"));
    const qrSvg = await screen.findByTestId("pairing-qr-svg");
    expect(qrSvg.tagName.toLowerCase()).toBe("svg");
    expect(qrSvg.querySelector("path")?.getAttribute("d")?.length).toBeGreaterThan(20);
    expect(screen.getByTestId("pairing-countdown")).toHaveTextContent(/Expires in (5:00|4:5\d)/);

    const pendingCountBefore = daemonCallOps(transport).filter((op) => op.op === "device_pair_pending").length;

    // 2. Phone scans QR and daemon emits DEVICE.PAIRING.REQUESTED over the existing subscription.
    const now = Date.now();
    transport.pending.push({
      requestId: "req-42",
      deviceId: "dev-iphone-16",
      label: "iPhone 16 Pro",
      platform: "ios",
      jktPrefix: "9f8e7d6c",
      sas: "7K2M",
      expiresAt: now + 240_000,
      requestedAt: now,
    });
    transport.emitStored("DEVICE.PAIRING.REQUESTED", {
      device_id: "dev-iphone-16",
      status: "pending",
      requestId: "req-42",
      label: "iPhone 16 Pro",
      platform: "ios",
      jktPrefix: "9f8e7d6c",
      requestedAt: now,
    });
    daemon.flushNow();

    // Event-triggered single hydration fetch brings the 4-char SAS code live (no polling).
    const sasEl = await screen.findByTestId("sas-code");
    expect(sasEl.textContent?.replace(/\s+/g, "")).toBe("7K2M");
    expect(screen.getByTestId("pending-pairing-row")).toHaveTextContent("iPhone 16 Pro");
    expect(screen.getByTestId("pending-pairing-row")).toHaveTextContent("iOS");
    const pendingCountAfter = daemonCallOps(transport).filter((op) => op.op === "device_pair_pending").length;
    expect(pendingCountAfter).toBe(pendingCountBefore + 1);

    // 3. Approve pairing -> sends request_id + sas, closes QR, shows device in Paired devices list.
    await userEvent.click(screen.getByTestId("approve-pairing-btn"));
    const deviceRow = await screen.findByTestId("paired-device-row");
    expect(deviceRow).toHaveTextContent("iPhone 16 Pro");
    expect(deviceRow).toHaveTextContent("iOS");
    expect(deviceRow).toHaveTextContent("Never connected");
    expect(screen.queryByTestId("pending-pairing-row")).toBeNull();
    expect(screen.queryByTestId("pairing-qr-section")).toBeNull();

    const approveOp = daemonCallOps(transport).find((op) => op.op === "device_pair_approve");
    expect(approveOp).toEqual({ op: "device_pair_approve", request_id: "req-42", sas: "7K2M" });

    // 4. Live DEVICE.SESSION.STARTED updates last seen and active indicator.
    transport.emitStored("DEVICE.SESSION.STARTED", {
      device_id: "dev-iphone-16",
      status: "active",
      generation: 1,
      lastSessionAt: Date.now(),
    });
    daemon.flushNow();
    await waitFor(() => expect(screen.getByTestId("paired-device-row")).toHaveTextContent("1 active"));
    expect(screen.getByTestId("paired-device-row")).toHaveTextContent(/Last seen/);

    // 5. Revoke requires confirmation dialog; cancelling keeps device active, confirming revokes it.
    await userEvent.click(within(screen.getByTestId("paired-device-row")).getByTestId("revoke-device-btn"));
    const dialog = await screen.findByTestId("revoke-device-dialog");
    expect(dialog).toHaveTextContent("Revoke iPhone 16 Pro?");
    await userEvent.click(within(dialog).getByTestId("revoke-device-cancel"));
    await waitFor(() => expect(screen.queryByTestId("revoke-device-dialog")).toBeNull());
    expect(screen.getByTestId("paired-device-row")).toBeInTheDocument();

    await userEvent.click(within(screen.getByTestId("paired-device-row")).getByTestId("revoke-device-btn"));
    const dialog2 = await screen.findByTestId("revoke-device-dialog");
    await userEvent.click(within(dialog2).getByTestId("revoke-device-confirm"));

    await waitFor(() => expect(screen.getByTestId("devices-empty")).toBeInTheDocument());
    expect(screen.getByTestId("revoked-devices-details")).toHaveTextContent("Revoked devices (1)");
    expect(daemonCallOps(transport)).toContainEqual({ op: "device_revoke", device_id: "dev-iphone-16" });
  });

  it("rejects a pending pairing request when Reject is clicked", async () => {
    const now = Date.now();
    transport.pending.push({
      requestId: "req-reject-1",
      deviceId: "dev-unknown",
      label: "Unknown Phone",
      platform: "android",
      jktPrefix: "11223344",
      sas: "9X4Q",
      expiresAt: now + 240_000,
      requestedAt: now,
    });
    render(DevicesSettingsPanel);

    const row = await screen.findByTestId("pending-pairing-row");
    expect(row).toHaveTextContent("Unknown Phone");
    expect(screen.getByTestId("sas-code").textContent?.replace(/\s+/g, "")).toBe("9X4Q");

    await userEvent.click(screen.getByTestId("reject-pairing-btn"));
    await waitFor(() => expect(screen.queryByTestId("pending-pairing-row")).toBeNull());
    expect(daemonCallOps(transport)).toContainEqual({ op: "device_pair_reject", request_id: "req-reject-1" });
  });

  it("shows expired state when the 5-minute countdown elapses and lets the user regenerate a QR code", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.setSystemTime(new Date("2026-11-30T12:00:00Z"));
    transport.nowMs = () => Date.now();

    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
    render(DevicesSettingsPanel);
    await screen.findByTestId("devices-empty");

    await user.click(screen.getByTestId("pair-phone-btn"));
    await screen.findByTestId("pairing-qr-svg");
    expect(screen.getByTestId("pairing-countdown")).toHaveTextContent("Expires in 5:00");

    await vi.advanceTimersByTimeAsync(5 * 60_000 + 1000);
    expect(await screen.findByTestId("pairing-expired")).toBeInTheDocument();
    expect(screen.queryByTestId("pairing-qr-svg")).toBeNull();

    await user.click(screen.getByTestId("regenerate-qr-btn"));
    await screen.findByTestId("pairing-qr-svg");
    expect(daemonCallOps(transport).filter((op) => op.op === "device_pair_start")).toHaveLength(2);
  });

  it("wires the `tamma://pair` deep link to open Settings → Devices and start pairing", async () => {
    ui.settingsSection = "ai-accounts";
    const unwire = wireEffects(daemon, ui);
    try {
      render(SettingsView);
      expect(screen.getByTestId("settings-content")).toHaveAttribute("data-section", "ai-accounts");

      transport.sink?.({
        kind: "shell.deep_link",
        route: { route: "pair", sessionId: "ps_live_1" },
        requiresConfirmation: false,
      });
      daemon.flushNow();

      await waitFor(() => expect(screen.getByTestId("settings-content")).toHaveAttribute("data-section", "devices"));
      expect(await screen.findByTestId("pairing-qr-svg")).toBeInTheDocument();
      expect(ui.notice).toBeNull();
    } finally {
      unwire();
    }
  });

  it("pairs another computer with SAS confirmation and shows it with a Computer badge", async () => {
    render(DevicesSettingsPanel);
    await screen.findByTestId("devices-empty");

    await userEvent.click(screen.getByTestId("add-computer-btn"));
    const uriInput = await screen.findByTestId("peer-uri-input");
    const labelInput = screen.getByTestId("peer-label-input");

    await userEvent.type(uriInput, "tamma://pair?v=1&host=host-studio-1&sfp=a&nfp=b&inv=tok&exp=9999999999999");
    await userEvent.type(labelInput, "Mac Studio");
    await userEvent.click(screen.getByTestId("connect-peer-btn"));

    const sasEl = await screen.findByTestId("peer-sas-code");
    expect(sasEl.textContent?.replace(/\s+/g, "")).toBe("K7M2");
    expect(daemonCallOps(transport)).toContainEqual({
      op: "device_peer_connect",
      uri: "tamma://pair?v=1&host=host-studio-1&sfp=a&nfp=b&inv=tok&exp=9999999999999",
    });

    // Finish connecting stays disabled until the user explicitly confirms the 4-character SAS code.
    const completeBtn = screen.getByTestId("complete-peer-btn");
    expect(completeBtn).toBeDisabled();
    await userEvent.click(screen.getByTestId("peer-sas-confirm-checkbox"));
    expect(completeBtn).toBeEnabled();

    await userEvent.click(completeBtn);
    expect(await screen.findByTestId("peer-connect-status")).toHaveTextContent("Connected to your other computer.");
    expect(daemonCallOps(transport)).toContainEqual({
      op: "device_peer_complete",
      pairing_id: "pair-comp-1",
      sas: "K7M2",
      label: "Mac Studio",
    });

    const row = await screen.findByTestId("paired-device-row");
    expect(row).toHaveTextContent("Mac Studio");
    expect(screen.getByTestId("device-kind-computer")).toHaveTextContent("Computer");
  });
});
