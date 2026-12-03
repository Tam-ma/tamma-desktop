import { daemon } from "../../../stores/daemon.svelte";

/** The window coming back to the front reads the tools again at most this often. */
export const FOCUS_REFRESH_MS = 60_000;

let lastFocusRefresh = 0;

/** Whether a focus at `now` should read the tools again (at most once a minute); records it. */
export function takeFocusRefresh(now: number): boolean {
  if (now - lastFocusRefresh < FOCUS_REFRESH_MS) return false;
  lastFocusRefresh = now;
  return true;
}

/** For tests. */
export function resetFocusRefresh(): void {
  lastFocusRefresh = 0;
}

/** Event the Providers settings listen for to check each tool again. */
export const TOOLS_REFRESHED_EVENT = "tamma:tools-refreshed";

/**
 * Asks the daemon to read the tool PATH again (the person's login shell, the install folders),
 * so a tool installed or moved since is found without restarting Tamma. `force` reads it now
 * ("Check again"); otherwise a read from the last few seconds is reused. Never throws.
 */
export async function refreshTools(force: boolean): Promise<void> {
  if (daemon.connection.phase !== "connected") return;
  try {
    await daemon.request("daemon_call", { op: { op: "provider_tools_refresh", force } });
  } catch {
    // An older daemon, or a dropped connection: detection still reads it again itself.
  }
}

/** The window came back to the front: read the tools again (at most once a minute). */
export function onWindowFocus(now = Date.now()): void {
  if (!takeFocusRefresh(now)) return;
  void refreshTools(false).then(() => {
    if (typeof window !== "undefined") window.dispatchEvent(new Event(TOOLS_REFRESHED_EVENT));
  });
}
