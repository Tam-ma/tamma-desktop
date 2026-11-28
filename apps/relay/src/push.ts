import { ENDPOINT_REF_PATTERN, WAKE_CODE_PATTERN } from "./protocol.js";

/**
 * Content-free wake triggers (MOBILE-REMOTE §7, story AC8).
 *
 * The payload is exactly `{ wakeCode }` — an opaque code the daemon chose and
 * registered; the daemon maps it to its own E2EE sync. The relay never
 * constructs notification text, titles, prompt snippets or diff content.
 */
export interface WakePayload {
  readonly wakeCode: string;
}

/** Where the daemon asked wakes to be routed (an opaque push-sender reference). */
export interface WakeRoute {
  readonly endpointRef: string;
}

export interface PushTriggerChannel {
  trigger(route: WakeRoute, payload: WakePayload): Promise<void>;
}

/** Build the only payload shape the relay may emit. Throws on non-opaque codes. */
export function buildWakePayload(wakeCode: string): WakePayload {
  if (!WAKE_CODE_PATTERN.test(wakeCode)) throw new TypeError("wakeCode must be an opaque token");
  return Object.freeze({ wakeCode });
}

export function isValidEndpointRef(value: unknown): value is string {
  return typeof value === "string" && ENDPOINT_REF_PATTERN.test(value);
}

/** No gateway configured: wakes are counted, not sent. */
export const noopPushTrigger: PushTriggerChannel = {
  async trigger() {},
};

/**
 * Posts `{ endpointRef, payload: { wakeCode } }` to a daemon-operated push
 * gateway that holds the APNs/FCM credentials and device tokens (the relay
 * holds neither).
 */
export function httpPushTrigger(
  gatewayUrl: string,
  token: string | undefined,
  fetchImpl: typeof fetch = fetch,
): PushTriggerChannel {
  return {
    async trigger(route, payload) {
      const response = await fetchImpl(gatewayUrl, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          ...(token ? { authorization: `Bearer ${token}` } : {}),
        },
        body: JSON.stringify({ endpointRef: route.endpointRef, payload: { wakeCode: payload.wakeCode } }),
      });
      if (!response.ok) throw new Error(`push gateway status ${response.status}`);
    },
  };
}
