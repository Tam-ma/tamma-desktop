import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { DaemonOp } from "../../ipc/daemon-ops";
import type { RemoteRouteKind } from "../../devices/model";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import DevicesSettingsPanel from "./DevicesSettingsPanel.svelte";

function reply(handle: (op: DaemonOp) => unknown) {
  return vi.spyOn(daemon, "request").mockImplementation(async (_command, args) => {
    if (!("op" in args)) throw new Error("Expected a daemon request");
    return handle(args.op);
  });
}
beforeEach(() => {
  daemon.state = initialDaemonState();
  daemon.connection.phase = "connected";
  daemon.connection.source = "tammad";
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

const routes = { lan: "Local network (LAN)", tailscale: "Tailscale", tunnel: "Cloudflare Tunnel", relay: "Tamma Relay" } satisfies Record<RemoteRouteKind, string>;

it.each(Object.entries(routes))("displays %s when the status read succeeds despite failure of other reads", async (kind, label) => {
  reply(op => {
    if (op.op === "remote_status") return { hostId: "local", activeRoute: kind };
    throw new Error("Busy");
  });
  render(DevicesSettingsPanel, { props: { page: "connection" } });
  expect(await screen.findByTestId("active-route-pill")).toHaveTextContent(label);
  expect(screen.queryByTestId("devices-error")).toBeNull();
});

it("dismisses a failed refresh and recovers the active route on retry", async () => {
  let ready = false;
  reply(op => {
    if (!ready) throw "Service restarting";
    return op.op === "remote_status" ? { hostId: "local", activeRoute: "lan" } : {};
  });
  render(DevicesSettingsPanel);
  expect(await screen.findByTestId("devices-error")).toHaveTextContent("Service restarting");
  await fireEvent.click(screen.getByTestId("devices-dismiss-error"));
  expect(screen.queryByTestId("devices-error")).toBeNull();
  ready = true;
  await fireEvent.click(screen.getByTestId("devices-refresh-btn"));
  expect(await screen.findByTestId("active-route-pill")).toHaveTextContent("Local network");
});

it("keeps a rejected relay edit in the field and retries it through the legacy daemon", async () => {
  let saved: unknown;
  let legacy = false;
  reply(op => {
    switch (op.op) {
      case "remote_config_get": throw new Error("Unknown method");
      case "config_resolve": return { value: { remote: { relay: { enabled: true, url: "https://old.example.invalid" } } } };
      case "remote_config_set": throw new Error(legacy ? "Unsupported method" : "Service unavailable");
      case "config_set_local": saved = op.value; return { applied: true };
      default: return {};
    }
  });
  render(DevicesSettingsPanel);
  const field = await screen.findByTestId("relay-url-input");
  await fireEvent.input(field, { target: { value: "https://new.example.invalid" } });
  await fireEvent.click(screen.getByTestId("relay-url-save-btn"));
  expect(await screen.findByTestId("devices-transport-error")).toHaveTextContent("Service unavailable");
  expect(field).toHaveValue("https://new.example.invalid");
  expect(daemon.state.remoteSettings.relayUrl).toContain("old.example.invalid");
  legacy = true;
  await fireEvent.click(screen.getByTestId("relay-url-save-btn"));
  expect(await screen.findByTestId("devices-transport-status")).toBeInTheDocument();
  expect(saved).toBe("https://new.example.invalid");
  expect(daemon.state.remoteSettings.relayUrl).toBe(saved);
});

it("retries pairing after an invalid invitation and copies the current invitation only", async () => {
  let count = 0;
  reply(op => {
    if (op.op !== "device_pair_start") return {};
    if (++count === 1) return {};
    return { invitationId: "invite-" + count, uri: "tamma://pair?id=" + count, expiresAt: Date.now() + 60000 };
  });
  let clipboard = "";
  let available = false;
  const clipboardDescriptor = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async (s: string) => {
    if (!available) throw new Error("Unavailable");
    clipboard = s;
  } } });
  try {
    render(DevicesSettingsPanel);
    await fireEvent.click(await screen.findByTestId("empty-pair-phone-btn"));
    expect(await screen.findByTestId("devices-error")).toHaveTextContent("invalid pairing invitation");
    await fireEvent.click(screen.getByTestId("pair-phone-btn"));
    const copy = await screen.findByTestId("copy-pairing-uri-btn");
    await fireEvent.click(copy);
    expect(copy).not.toHaveTextContent("Copied");
    await fireEvent.click(screen.getByTestId("devices-start-pairing-secondary"));
    available = true;
    await fireEvent.click(copy);
    await waitFor(() => expect(copy).toHaveTextContent("Copied"));
    expect(clipboard).toBe("tamma://pair?id=3");
    await fireEvent.click(screen.getByTestId("close-pairing-btn"));
    expect(screen.queryByTestId("pairing-qr-section")).toBeNull();
  } finally {
    if (clipboardDescriptor) Object.defineProperty(navigator, "clipboard", clipboardDescriptor);
    else Reflect.deleteProperty(navigator, "clipboard");
  }
});

it("retains a failed peer challenge for retry and clears it when the editor closes", async () => {
  let attempts = 0;
  reply(op => {
    if (op.op === "device_peer_connect") return ++attempts === 1 ? {} :
      { pairingId: "peer", sas: "ABCD", route: "lan", remoteHostId: "other", expiresAt: Date.now() + 60000 };
    if (op.op === "device_peer_complete") throw "Peer unavailable";
    return {};
  });
  render(DevicesSettingsPanel);
  await fireEvent.click(screen.getByTestId("add-computer-btn"));
  await fireEvent.input(screen.getByTestId("peer-uri-input"), { target: { value: "tamma://pair?id=demo" } });
  await fireEvent.click(screen.getByTestId("connect-peer-btn"));
  expect(await screen.findByTestId("peer-connect-error")).toHaveTextContent("Could not start pairing");
  await fireEvent.click(screen.getByTestId("connect-peer-btn"));
  const confirm = await screen.findByTestId("complete-peer-btn");
  expect(confirm).toBeDisabled();
  await fireEvent.click(screen.getByTestId("peer-sas-confirm-checkbox"));
  await fireEvent.click(confirm);
  expect(await screen.findByTestId("peer-connect-error")).toHaveTextContent("Peer unavailable");
  expect(confirm).toBeEnabled();
  await fireEvent.click(screen.getByTestId("close-add-computer-btn"));
  await fireEvent.click(screen.getByTestId("add-computer-btn"));
  expect(screen.getByTestId("peer-uri-input")).toHaveValue("");
  expect(screen.queryByTestId("peer-connect-error")).toBeNull();
});
