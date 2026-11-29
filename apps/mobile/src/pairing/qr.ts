/**
 * Pairing QR payload (D7-1 contract, UX §2): five-minute, single-use invitation
 * carrying the host's signing + Noise key fingerprints and *untrusted* route
 * hints. Parsed by hand (RN's URL lacks a full `searchParams`).
 *
 *   tamma://pair?v=1&host=<hostId>&hfp=<b64url43>&nfp=<b64url43>&inv=<token>&exp=<unixMs>&r=lan:…,ts:…,relay:…
 */

import { HOST_ID_PATTERN } from "../contracts/relay";
import type { RouteKind } from "../contracts/model";

export const PAIRING_TTL_MS = 5 * 60_000;
const FINGERPRINT = /^[A-Za-z0-9_-]{43}$/;
const INVITATION = /^[A-Za-z0-9_-]{22,128}$/;

export interface RouteHint {
  readonly kind: RouteKind;
  readonly address: string;
  /** Route hints are untrusted until paired authentication succeeds over them. */
  readonly trusted: false;
}

export interface PairingInvitation {
  readonly hostId: string;
  readonly hostSigningFingerprint: string;
  readonly hostNoiseFingerprint: string;
  readonly invitation: string;
  readonly expiresAt: number;
  readonly routes: readonly RouteHint[];
}

export type QrParseError = "not-a-pairing-code" | "unsupported-version" | "malformed" | "expired";

export type QrParseResult =
  | { readonly ok: true; readonly invitation: PairingInvitation }
  | { readonly ok: false; readonly error: QrParseError };

const HINT_KINDS: Readonly<Record<string, RouteKind>> = { lan: "lan", ts: "tailscale", cf: "tunnel", relay: "relay" };

function parseQuery(query: string): Map<string, string> | null {
  const out = new Map<string, string>();
  for (const part of query.split("&")) {
    if (part.length === 0) continue;
    const eq = part.indexOf("=");
    if (eq <= 0) return null;
    try {
      const key = decodeURIComponent(part.slice(0, eq));
      if (out.has(key)) return null; // duplicated keys are ambiguous — refuse
      out.set(key, decodeURIComponent(part.slice(eq + 1)));
    } catch {
      return null;
    }
  }
  return out;
}

export function parsePairingQr(raw: string, nowMs: number): QrParseResult {
  const prefix = "tamma://pair?";
  if (!raw.startsWith(prefix)) return { ok: false, error: "not-a-pairing-code" };
  const params = parseQuery(raw.slice(prefix.length));
  if (!params) return { ok: false, error: "malformed" };
  if (params.get("v") !== "1") return { ok: false, error: "unsupported-version" };

  const hostId = params.get("host") ?? "";
  const hfp = params.get("hfp") ?? "";
  const nfp = params.get("nfp") ?? "";
  const inv = params.get("inv") ?? "";
  const exp = Number(params.get("exp"));
  if (!HOST_ID_PATTERN.test(hostId) || !FINGERPRINT.test(hfp) || !FINGERPRINT.test(nfp) || !INVITATION.test(inv)) {
    return { ok: false, error: "malformed" };
  }
  if (!Number.isSafeInteger(exp) || exp - nowMs > PAIRING_TTL_MS + 60_000) return { ok: false, error: "malformed" };
  if (exp <= nowMs) return { ok: false, error: "expired" };

  const routes: RouteHint[] = [];
  for (const entry of (params.get("r") ?? "").split(",")) {
    if (entry.length === 0) continue;
    const colon = entry.indexOf(":");
    const kind = HINT_KINDS[entry.slice(0, colon)];
    const address = entry.slice(colon + 1);
    if (colon <= 0 || !kind || address.length === 0 || address.length > 256) return { ok: false, error: "malformed" };
    routes.push({ kind, address, trusted: false });
  }

  return {
    ok: true,
    invitation: Object.freeze({
      hostId,
      hostSigningFingerprint: hfp,
      hostNoiseFingerprint: nfp,
      invitation: inv,
      expiresAt: exp,
      routes: Object.freeze(routes),
    }),
  };
}
