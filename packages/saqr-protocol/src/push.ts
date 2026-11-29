import { ENDPOINT_REF_PATTERN, WAKE_CODE_PATTERN } from "./protocol.js";

/**
 * Content-free wake triggers (MOBILE-REMOTE §7, D7-3 AC8, D7-5).
 *
 * The payload is exactly `{ wakeCode }` — an opaque code the daemon chose and
 * registered; the daemon maps it to its own E2EE sync. Nothing on the push
 * path ever carries notification text, titles, prompt snippets or diff content.
 */
export interface WakePayload {
  readonly wakeCode: string;
}

/** Where the daemon asked wakes to be routed (an opaque push-sender reference). */
export interface WakeRoute {
  readonly endpointRef: string;
}

/** Build the only push payload shape allowed on the wire. Throws on non-opaque codes. */
export function buildWakePayload(wakeCode: string): WakePayload {
  if (!WAKE_CODE_PATTERN.test(wakeCode)) throw new TypeError("wakeCode must be an opaque token");
  return Object.freeze({ wakeCode });
}

export function isValidEndpointRef(value: unknown): value is string {
  return typeof value === "string" && ENDPOINT_REF_PATTERN.test(value);
}
