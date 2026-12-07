/**
 * Tamma account sign-in for API callers (Tamma Desktop): an Ed25519 **Seat JWT** issued by
 * tamma-desktop-web, verified against its published keys
 * (`TAMMA_SEAT_KEYS_URL` → `/.well-known/tamma-seat-keys.json`), plus a **DPoP proof** from the
 * device key the seat is bound to (`cnf.jkt`), so a copied bearer is useless on its own.
 *
 * Seat JWT (pinned to tamma-desktop-web `src/lib/seat.ts`):
 *   header  { alg: "EdDSA", typ: "JWT", kid }
 *   payload { iss, aud: "tamma-brain", sub, tid, iat, nbf, exp, seat_tier, tamma_ai_enabled,
 *             surface: "desktop", cnf: { jkt } }
 *
 * DPoP proof (pinned to tamma-brain-client `DeviceIdentity::sign_dpop`):
 *   `b64url(json{htm, htu, iat_ms, jti, device_id, ath}) "." b64url(ed25519 sig over the first part)`
 * sent as the `DPoP` header, with the device's raw public key in `X-Tamma-Device-Key`
 * (`b64url(sha256(key))` must equal `cnf.jkt`). `htu` is the request path, `ath` is
 * `b64url(sha256(bearer))`, and `iat_ms` must be within ±2 minutes.
 *
 * The workspace is the tenant: `tid` maps to a stable hosted tenant id and `(tid, sub)` to a
 * hosted account id (both one-way digests, so neither leaks the raw Tamma ids into URLs).
 */

import { b64url, fromB64url, toHex, utf8 } from "@tamma/lawh-viewer";

export const SEAT_AUDIENCE = "tamma-brain";
export const DPOP_WINDOW_MS = 2 * 60 * 1000;
const KEYS_TTL_MS = 5 * 60 * 1000;
const MAX_JWT = 4096;
const SEAT_ID = /^[A-Za-z0-9._:-]{1,128}$/;

export interface SeatKey {
  readonly kid: string;
  readonly public_key_b64url: string;
}

export interface SeatKeySet {
  readonly issuer: string;
  readonly audience: string;
  readonly keys: readonly SeatKey[];
}

export interface SeatIdentity {
  /** Hosted tenant id for the seat's workspace (`tid`). */
  readonly tenantId: string;
  /** Hosted account id for this seat inside that workspace. */
  readonly account: string;
  readonly expiresAt: number;
  /** DPoP proof id (replay-fenced by the tenant). */
  readonly jti: string;
}

export type FetchLike = (url: string) => Promise<{ ok: boolean; json(): Promise<unknown> }>;

let cached: { url: string; at: number; set: SeatKeySet } | null = null;

/** Test hook: forget the per-isolate key cache. */
export function resetSeatKeyCache(): void {
  cached = null;
}

function parseKeySet(v: unknown): SeatKeySet | null {
  if (typeof v !== "object" || v === null) return null;
  const o = v as Record<string, unknown>;
  if (typeof o["issuer"] !== "string" || !Array.isArray(o["keys"])) return null;
  const keys: SeatKey[] = [];
  for (const k of o["keys"] as unknown[]) {
    const r = (k ?? {}) as Record<string, unknown>;
    if (typeof r["kid"] === "string" && typeof r["public_key_b64url"] === "string" && (r["alg"] === undefined || r["alg"] === "EdDSA")) {
      keys.push({ kid: r["kid"], public_key_b64url: r["public_key_b64url"] });
    }
  }
  if (keys.length === 0) return null;
  return { issuer: o["issuer"], audience: typeof o["audience"] === "string" ? o["audience"] : SEAT_AUDIENCE, keys };
}

/** The issuer's current seat keys, cached for five minutes per isolate. */
export async function seatKeys(url: string | undefined, now: number, fetchKeys: FetchLike): Promise<SeatKeySet | null> {
  if (!url || !url.startsWith("https://")) return null;
  if (cached && cached.url === url && now - cached.at < KEYS_TTL_MS) return cached.set;
  try {
    const res = await fetchKeys(url);
    if (!res.ok) return cached?.url === url ? cached.set : null;
    const set = parseKeySet(await res.json());
    if (!set) return null;
    cached = { url, at: now, set };
    return set;
  } catch {
    // Issuer briefly unreachable: keep using keys fetched earlier (they only ever rotate in).
    return cached?.url === url ? cached.set : null;
  }
}

function decodeJson(part: string): Record<string, unknown> | null {
  const bytes = fromB64url(part);
  if (!bytes) return null;
  try {
    const v: unknown = JSON.parse(new TextDecoder().decode(bytes));
    return typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

async function ed25519Verify(publicKey: Uint8Array, signature: Uint8Array, message: Uint8Array): Promise<boolean> {
  if (publicKey.byteLength !== 32 || signature.byteLength !== 64) return false;
  try {
    const key = await crypto.subtle.importKey("raw", new Uint8Array(publicKey), { name: "Ed25519" }, false, ["verify"]);
    return await crypto.subtle.verify({ name: "Ed25519" }, key, new Uint8Array(signature), new Uint8Array(message));
  } catch {
    return false;
  }
}

async function sha256(bytes: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", new Uint8Array(bytes)));
}

/** Hosted tenant id for a Tamma workspace id (`tid`). */
export async function tenantForWorkspace(tid: string): Promise<string> {
  return `w-${toHex(await sha256(utf8(`tamma-lawh/tenant/v1|${tid}`))).slice(0, 40)}`;
}

/** Hosted account id for one seat (`sub`) inside one Tamma workspace (`tid`). */
export async function accountForSeat(tid: string, sub: string): Promise<string> {
  return `u-${toHex(await sha256(utf8(`tamma-lawh/account/v1|${tid}|${sub}`))).slice(0, 40)}`;
}

export interface SeatRequest {
  readonly method: string;
  readonly path: string;
  readonly bearer: string;
  readonly dpop: string | null;
  readonly deviceKey: string | null;
}

/**
 * Verifies a Seat JWT and its DPoP proof. Every failure is `null` (one uniform 401); nothing
 * about the token or proof is logged or echoed.
 */
export async function verifySeat(req: SeatRequest, keys: SeatKeySet | null, now: number): Promise<SeatIdentity | null> {
  if (!keys || req.bearer.length === 0 || req.bearer.length > MAX_JWT) return null;
  const parts = req.bearer.split(".");
  if (parts.length !== 3) return null;
  const [h, p, s] = parts as [string, string, string];
  const header = decodeJson(h);
  const claims = decodeJson(p);
  const sig = fromB64url(s);
  if (!header || !claims || !sig || header["alg"] !== "EdDSA") return null;
  const key = typeof header["kid"] === "string" ? keys.keys.find((k) => k.kid === header["kid"]) : keys.keys.length === 1 ? keys.keys[0] : undefined;
  const pub = key ? fromB64url(key.public_key_b64url) : null;
  if (!pub || !(await ed25519Verify(pub, sig, utf8(`${h}.${p}`)))) return null;
  const exp = claims["exp"];
  const nbf = claims["nbf"];
  const sub = claims["sub"];
  const tid = claims["tid"];
  const cnf = claims["cnf"] as Record<string, unknown> | undefined;
  if (claims["iss"] !== keys.issuer || claims["aud"] !== (keys.audience || SEAT_AUDIENCE)) return null;
  if (typeof exp !== "number" || exp * 1000 <= now) return null;
  if (typeof nbf === "number" && nbf * 1000 > now + 30_000) return null;
  if (typeof sub !== "string" || typeof tid !== "string" || !SEAT_ID.test(sub) || !SEAT_ID.test(tid)) return null;
  const jkt = cnf && typeof cnf["jkt"] === "string" ? cnf["jkt"] : null;
  if (!jkt) return null;

  // Proof of possession of the device key the seat is bound to.
  if (!req.dpop || !req.deviceKey || req.dpop.length > 2048) return null;
  const devicePub = fromB64url(req.deviceKey);
  if (!devicePub || devicePub.byteLength !== 32 || b64url(await sha256(devicePub)) !== jkt) return null;
  const [proofBody, proofSig, extra] = req.dpop.split(".");
  if (!proofBody || !proofSig || extra !== undefined) return null;
  const proofSigBytes = fromB64url(proofSig);
  if (!proofSigBytes || !(await ed25519Verify(devicePub, proofSigBytes, utf8(proofBody)))) return null;
  const proof = decodeJson(proofBody);
  if (!proof) return null;
  const iat = proof["iat_ms"];
  const jti = proof["jti"];
  if (proof["htm"] !== req.method.toUpperCase() || proof["htu"] !== req.path) return null;
  if (typeof iat !== "number" || Math.abs(now - iat) > DPOP_WINDOW_MS) return null;
  if (typeof jti !== "string" || !/^[A-Za-z0-9_-]{8,128}$/.test(jti)) return null;
  if (proof["ath"] !== b64url(await sha256(utf8(req.bearer)))) return null;

  return {
    tenantId: await tenantForWorkspace(tid),
    account: await accountForSeat(tid, sub),
    expiresAt: exp * 1000,
    jti,
  };
}

/** A compact three-segment JWT (as opposed to the two-segment hosted session). */
export function looksLikeJwt(token: string): boolean {
  return token.split(".").length === 3;
}
