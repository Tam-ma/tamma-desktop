/**
 * Settings → Automation → Sites and secrets: local servers (action `net.listen.local`), on by default
 * and never asked, and what this computer's sandbox gives them.
 *
 * `host_loopback` (macOS): commands share this computer's loopback; while a server is up it can
 * be reached from the local network. `private` (Linux with bubblewrap): a run's commands share a
 * network of their own. Off turns both off. Anything else: the sandbox doesn't limit commands'
 * network here, so the setting has no effect.
 */
import { obj } from "../ipc/daemon-ops";

export type LocalServerReach = "host_loopback" | "private" | "unsupported";

export interface LocalServerSetting {
  enabled: boolean;
  reach: LocalServerReach;
}

export function parseLocalServer(raw: unknown): LocalServerSetting {
  const v = obj(raw);
  const reach = v["reach"] === "host_loopback" || v["reach"] === "private" ? v["reach"] : "unsupported";
  // Only an explicit true reads as on: a malformed reply never shows the allowance as given.
  return { enabled: v["enabled"] === true, reach };
}
