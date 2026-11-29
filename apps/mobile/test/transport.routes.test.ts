import { describe, expect, it } from "vitest";

import { connectionIndicator } from "../src/transport/connectionView";
import { ROUTE_PREFERENCE, RouteManager, switchToast, type ConnectionStatus, type TransportSwitchedEvent } from "../src/transport/routeManager";
import { fakeClock, FakeConnector } from "./support/doubles";

function setup(reach: { lan?: boolean; tailscale?: boolean; relay?: boolean } = {}) {
  const clock = fakeClock();
  const lan = new FakeConnector("lan", reach.lan ?? true);
  const tailscale = new FakeConnector("tailscale", reach.tailscale ?? true);
  const relay = new FakeConnector("relay", reach.relay ?? true);
  const statuses: ConnectionStatus[] = [];
  const switches: TransportSwitchedEvent[] = [];
  // Connectors passed out of order on purpose: the manager sorts by preference.
  const manager = new RouteManager({
    connectors: [relay, lan, tailscale],
    now: clock.now,
    attemptTimeoutMs: 25,
    onStatus: (s) => statuses.push(s),
    onSwitch: (e) => switches.push(e),
  });
  return { clock, lan, tailscale, relay, manager, statuses, switches };
}

describe("route manager: LAN → Tailscale → Relay", () => {
  it("prefers LAN/mDNS", async () => {
    const { manager, tailscale, relay } = setup();
    expect(ROUTE_PREFERENCE).toEqual(["lan", "tailscale", "tunnel", "relay"]);
    await manager.connect();
    expect(manager.activeRoute).toBe("lan");
    expect(tailscale.attempts + relay.attempts).toBe(0);
  });

  it("falls back to Tailscale, then to the E2EE relay, then offline", async () => {
    const a = setup({ lan: false });
    await a.manager.connect();
    expect(a.manager.activeRoute).toBe("tailscale");

    const b = setup({ lan: false, tailscale: false });
    await b.manager.connect();
    expect(b.manager.activeRoute).toBe("relay");

    const c = setup({ lan: false, tailscale: false, relay: false });
    const status = await c.manager.connect();
    expect(status.status).toBe("offline");
    expect(c.manager.session).toBeNull();
  });

  it("switches LAN → relay on loss with an honest toast and TRANSPORT.SWITCHED", async () => {
    const { manager, lan, tailscale, switches, statuses } = setup({ tailscale: false });
    await manager.connect();
    lan.reachable = false;
    lan.last!.drop();
    expect(manager.status.status).toBe("reconnecting");
    await manager.idle();
    expect(manager.activeRoute).toBe("relay");
    const event = switches.at(-1)!;
    expect(event).toMatchObject({ type: "TRANSPORT.SWITCHED", from: "lan", to: "relay", reason: "LAN lost" });
    expect(switchToast(event)).toBe("switched to relay — LAN lost");
    expect(statuses.map((s) => s.status)).toContain("reconnecting");
    expect(tailscale.attempts).toBe(1);
  });

  it("upgrades from relay back to LAN only when LAN actually connects, closing the relay session", async () => {
    const { manager, lan, relay } = setup({ lan: false, tailscale: false });
    await manager.connect();
    expect(await manager.probeUpgrade()).toBe(false);
    expect(manager.activeRoute).toBe("relay");
    lan.reachable = true;
    expect(await manager.probeUpgrade()).toBe(true);
    expect(manager.activeRoute).toBe("lan");
    expect(relay.last!.closed).toBe(true);
    // the replaced relay session closing does not trigger a reconnect
    relay.last!.drop();
    expect(manager.activeRoute).toBe("lan");
  });

  it("bounds a hung attempt with a timeout and moves on", async () => {
    const { manager, lan } = setup();
    lan.behaviour = "hang";
    await manager.connect();
    expect(manager.activeRoute).toBe("tailscale");
  });

  it("a revoked device stops trying (no retry loop) and shows the red state", async () => {
    const { manager, lan, tailscale } = setup();
    lan.behaviour = "revoked";
    const status = await manager.connect();
    expect(status.status).toBe("revoked");
    expect(tailscale.attempts).toBe(0);
    await manager.connect();
    expect(lan.attempts).toBe(1);
    expect(connectionIndicator(manager.status, null, 0)).toMatchObject({ dot: "revoked", color: "red", detail: "re-pair to continue" });
  });

  it("is single-flight: concurrent connects share one walk", async () => {
    const { manager, lan } = setup();
    await Promise.all([manager.connect(), manager.connect(), manager.connect()]);
    expect(lan.attempts).toBe(1);
  });
});

describe("connection indicator (LAN | Tailscale | E2EE Relay | Offline)", () => {
  const at = (route: "lan" | "tailscale" | "relay"): ConnectionStatus => ({ status: "connected", route, since: 0, generation: 1 });
  const synced = Date.UTC(2026, 10, 28, 14, 2);

  it("labels each route honestly, relay in blue", () => {
    expect(connectionIndicator(at("lan"), synced, 0)).toMatchObject({ routeLabel: "LAN", label: "workstation (LAN)", color: "green" });
    expect(connectionIndicator(at("tailscale"), synced, 0)).toMatchObject({ routeLabel: "Tailscale", color: "green" });
    expect(connectionIndicator(at("relay"), synced, 0)).toMatchObject({ routeLabel: "E2EE Relay", label: "workstation (relay)", color: "blue" });
    expect(connectionIndicator({ status: "offline", since: 0, generation: 1 }, synced, 2)).toMatchObject({
      routeLabel: "Offline",
      color: "gray",
      detail: "last synced 14:02 · 2 queued",
    });
  });

  it("only the reconnecting amber dot pulses", () => {
    expect(connectionIndicator({ status: "reconnecting", lost: "lan", generation: 1 }, null, 0).pulses).toBe(true);
    expect(connectionIndicator(at("relay"), null, 0).pulses).toBe(false);
  });
});
