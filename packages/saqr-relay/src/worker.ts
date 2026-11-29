/**
 * Stateless ingress Worker: parse the route, verify the DPoP proof signature
 * and request binding, then fan the connection into the host's Durable Object
 * (`idFromName(hostId)`). It owns no state; allowlist, replay cache, presence
 * and held frames all live in the per-host DO.
 */

import { verifyDpopProof } from "@tamma/saqr-protocol/dpop";
import { HostRelayDO, INTERNAL_HEADERS } from "./host-do.js";
import { errorResponse, jsonResponse } from "./http.js";
import { DEFAULT_LIMITS, DEVICE_ID_PATTERN, HOST_ID_PATTERN, PAIRING_HANDLE_PATTERN, ROLES, type Role } from "@tamma/saqr-protocol/protocol";
import { PRIVACY_STATEMENT } from "@tamma/saqr-protocol/privacy";
import type { RelayEnv } from "./runtime.js";

export { HostRelayDO };

const CONNECT_ROUTE = /^\/v1\/hosts\/([^/]+)\/connect$/;
/** Client-supplied header: the host's current device-registry generation. */
export const ALLOWLIST_GENERATION_HEADER = "x-tamma-allowlist-generation";

export interface IngressOptions {
  readonly now: number;
}

export async function handleRequest(request: Request, env: RelayEnv, options: IngressOptions): Promise<Response> {
  const url = new URL(request.url);

  if (url.pathname === "/healthz") return jsonResponse({ ok: true });
  if (url.pathname === "/v1/privacy") {
    return request.method === "GET" ? jsonResponse(PRIVACY_STATEMENT) : errorResponse("METHOD_NOT_ALLOWED");
  }

  const match = CONNECT_ROUTE.exec(url.pathname);
  if (!match) return errorResponse("NOT_FOUND");
  if (request.method !== "GET") return errorResponse("METHOD_NOT_ALLOWED");
  if ((request.headers.get("upgrade") ?? "").toLowerCase() !== "websocket") return errorResponse("UPGRADE_REQUIRED");

  const hostId = match[1] ?? "";
  if (!HOST_ID_PATTERN.test(hostId)) return errorResponse("BAD_REQUEST");
  const role = url.searchParams.get("role");
  if (!role || !(ROLES as readonly string[]).includes(role)) return errorResponse("BAD_REQUEST");

  if (env.INGRESS_RATE_LIMITER) {
    // Keyed per client address + host + role; the address is used only as a bucket key, never logged.
    const client = request.headers.get("cf-connecting-ip") ?? "unknown";
    const { success } = await env.INGRESS_RATE_LIMITER.limit({ key: `${client}|${hostId}|${role}` });
    if (!success) return errorResponse("RATE_LIMITED");
  }

  const proof = request.headers.get("dpop");
  if (!proof) return errorResponse("UNAUTHENTICATED");
  const htuBase = env.RELAY_PUBLIC_ORIGIN ? new URL(url.pathname, env.RELAY_PUBLIC_ORIGIN).toString() : request.url;
  const verified = await verifyDpopProof(proof, {
    method: request.method,
    url: htuBase,
    now: options.now,
    maxAgeMs: DEFAULT_LIMITS.dpopMaxAgeMs,
    maxFutureSkewMs: DEFAULT_LIMITS.dpopMaxFutureSkewMs,
  });
  if (!verified.ok) return errorResponse("DPOP_INVALID");
  const { jkt, jti } = verified.proof;

  // Fresh header set: client-supplied internal headers can never reach the DO.
  const headers = new Headers({
    upgrade: "websocket",
    [INTERNAL_HEADERS.hostId]: hostId,
    [INTERNAL_HEADERS.role]: role,
    [INTERNAL_HEADERS.jkt]: jkt,
    [INTERNAL_HEADERS.jti]: jti,
  });

  switch (role as Role) {
    case "host": {
      if (jkt !== hostId) return errorResponse("HOST_KEY_MISMATCH");
      const generation = request.headers.get(ALLOWLIST_GENERATION_HEADER);
      if (generation !== null) {
        if (!/^\d{1,15}$/.test(generation)) return errorResponse("BAD_REQUEST");
        headers.set(INTERNAL_HEADERS.allowlistGeneration, generation);
      }
      break;
    }
    case "device": {
      const deviceId = url.searchParams.get("deviceId");
      if (!deviceId || !DEVICE_ID_PATTERN.test(deviceId)) return errorResponse("BAD_REQUEST");
      headers.set(INTERNAL_HEADERS.deviceId, deviceId);
      break;
    }
    case "pairing": {
      const pairingHandle = url.searchParams.get("pairingHandle");
      if (!pairingHandle || !PAIRING_HANDLE_PATTERN.test(pairingHandle)) return errorResponse("BAD_REQUEST");
      headers.set(INTERNAL_HEADERS.pairingHandle, pairingHandle);
      break;
    }
  }

  const stub = env.HOST_RELAY.get(env.HOST_RELAY.idFromName(hostId));
  return stub.fetch(new Request("https://host-relay.internal/connect", { method: "GET", headers }));
}

export default {
  async fetch(request: Request, env: RelayEnv): Promise<Response> {
    try {
      return await handleRequest(request, env, { now: Date.now() });
    } catch {
      return errorResponse("INTERNAL");
    }
  },
};
