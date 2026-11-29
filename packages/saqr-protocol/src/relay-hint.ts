/**
 * The QR's relay hint (D7-1 pairing contract, relay half). The hint is
 * untrusted until paired authentication succeeds; it only tells the phone
 * where to dial and which single-use pairing handle to present.
 */

import { HOST_ID_PATTERN, PAIRING_HANDLE_PATTERN } from "./protocol.js";

export interface RelayHint {
  readonly v: 1;
  readonly url: string;
  readonly pairingHandle: string;
}

export function buildRelayHint(relayOrigin: string, hostId: string, pairingHandle: string): RelayHint {
  if (!HOST_ID_PATTERN.test(hostId)) throw new TypeError("invalid hostId");
  if (!PAIRING_HANDLE_PATTERN.test(pairingHandle)) throw new TypeError("invalid pairingHandle");
  const origin = new URL(relayOrigin);
  if (origin.protocol !== "https:" && origin.protocol !== "wss:") throw new TypeError("relay must use TLS");
  return { v: 1, url: `wss://${origin.host}/v1/hosts/${hostId}/connect`, pairingHandle };
}

export function parseRelayHint(input: unknown): RelayHint | null {
  if (typeof input !== "object" || input === null) return null;
  const { v, url, pairingHandle } = input as Record<string, unknown>;
  if (v !== 1 || typeof url !== "string" || typeof pairingHandle !== "string") return null;
  if (!PAIRING_HANDLE_PATTERN.test(pairingHandle)) return null;
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return null;
  }
  if (parsed.protocol !== "wss:" || parsed.search !== "" || parsed.hash !== "") return null;
  const match = /^\/v1\/hosts\/([^/]+)\/connect$/.exec(parsed.pathname);
  if (!match || !HOST_ID_PATTERN.test(match[1] ?? "")) return null;
  return { v: 1, url, pairingHandle };
}

/** The pairing-role connect URL the phone dials from a hint. */
export function pairingConnectUrl(hint: RelayHint): string {
  const url = new URL(hint.url);
  url.searchParams.set("role", "pairing");
  url.searchParams.set("pairingHandle", hint.pairingHandle);
  return url.toString();
}
