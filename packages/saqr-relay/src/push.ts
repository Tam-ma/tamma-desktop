import type { WakePayload, WakeRoute } from "@tamma/saqr-protocol/push";

/**
 * Relay-side delivery of content-free wake triggers. The payload contract
 * (`{ wakeCode }` only) lives in `@tamma/saqr-protocol/push`; this module only
 * moves it to a daemon-operated push gateway.
 */
export { buildWakePayload, isValidEndpointRef, type WakePayload, type WakeRoute } from "@tamma/saqr-protocol/push";

export interface PushTriggerChannel {
  trigger(route: WakeRoute, payload: WakePayload): Promise<void>;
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
