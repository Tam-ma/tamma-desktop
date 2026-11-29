/**
 * `ConnectionStatusDot` truth table (UX §8, DESIGN-SYSTEM §4.21): the header
 * and Settings render exactly one of LAN | Tailscale | E2EE Relay | Offline
 * (plus the transient reconnecting and the terminal revoked states).
 */

import { formatClock } from "../core/time";
import type { ConnectionStatus } from "./routeManager";

export type DotState = "ok-lan" | "ok-tailscale" | "ok-relay" | "reconnecting" | "offline" | "revoked";
export type DotColor = "green" | "blue" | "amber" | "gray" | "red";

export interface ConnectionIndicator {
  readonly dot: DotState;
  readonly color: DotColor;
  /** Short route label: "LAN" | "Tailscale" | "E2EE Relay" | "Offline" | "Reconnecting" | "Revoked". */
  readonly routeLabel: string;
  /** Header label, honest about the path: "workstation (relay)". */
  readonly label: string;
  readonly detail: string;
  /** Amber pulses ≤ 1 Hz — the only animated status indicator allowed. */
  readonly pulses: boolean;
  readonly accessibilityLabel: string;
}

export function connectionIndicator(
  status: ConnectionStatus,
  syncedAt: number | null,
  queuedCount: number,
  tzOffsetMinutes = 0,
): ConnectionIndicator {
  const synced = syncedAt === null ? "never synced" : `last synced ${formatClock(syncedAt, tzOffsetMinutes)}`;
  const queued = queuedCount > 0 ? ` · ${queuedCount} queued` : "";
  const make = (dot: DotState, color: DotColor, routeLabel: string, label: string, detail: string): ConnectionIndicator => ({
    dot,
    color,
    routeLabel,
    label,
    detail,
    pulses: dot === "reconnecting",
    accessibilityLabel: `Connection: ${label}. ${detail}`,
  });
  switch (status.status) {
    case "connected":
      if (status.route === "lan") return make("ok-lan", "green", "LAN", "workstation (LAN)", synced + queued);
      if (status.route === "tailscale") return make("ok-tailscale", "green", "Tailscale", "workstation (Tailscale)", synced + queued);
      return make("ok-relay", "blue", "E2EE Relay", "workstation (relay)", synced + queued);
    case "connecting":
    case "reconnecting":
      return make("reconnecting", "amber", "Reconnecting", "reconnecting", synced + queued);
    case "offline":
      return make("offline", "gray", "Offline", "offline", synced + queued);
    case "revoked":
      return make("revoked", "red", "Revoked", "this device was revoked", "re-pair to continue");
  }
}
