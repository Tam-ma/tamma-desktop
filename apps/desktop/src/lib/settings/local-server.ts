/**
 * Settings → Agents → Sites and secrets: whether the project's confirmed test command may run a
 * local test server (action `net.listen.local`), and what this computer's sandbox can give it.
 *
 * `host_loopback` (macOS): the setting applies; while a granted server is up it can be reached
 * from the local network. `private` (Linux with bubblewrap): tests already meet their server on
 * the sandbox's own network, so there is nothing to turn on. Anything else: the sandbox can't
 * give one here, so the setting has no effect.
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
