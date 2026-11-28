/**
 * Edge DPoP-lite (RFC 9449 proof check) — a cheap refusal gate, not
 * authorization (implementation plan D1). The relay checks:
 *
 * - the proof is a compact JWS with `typ: dpop+jwt`, an allowed `alg` and an
 *   embedded *public* JWK;
 * - the signature verifies against that JWK (signature verification only);
 * - `htm`/`htu` bind it to this request, `iat` is fresh and `jti` is present
 *   (replay is rejected by the host's Durable Object `jti` cache);
 * - the RFC 7638 JWK thumbprint (`jkt`), which the DO matches against the
 *   host-mirrored device allowlist (or, for hosts, against the host id).
 *
 * Full DPoP + Noise channel binding stays daemon-side: the host re-validates
 * every session even when the relay accepted the socket.
 */

export interface DpopCheckOptions {
  readonly method: string;
  readonly url: string;
  readonly now: number;
  readonly maxAgeMs: number;
  readonly maxFutureSkewMs: number;
}

export interface DpopProofInfo {
  readonly jkt: string;
  readonly jti: string;
  readonly iatMs: number;
}

export type DpopFailure =
  | "malformed"
  | "unsupported_alg"
  | "bad_jwk"
  | "bad_signature"
  | "htm_mismatch"
  | "htu_mismatch"
  | "stale"
  | "bad_jti";

export type DpopResult =
  | { readonly ok: true; readonly proof: DpopProofInfo }
  | { readonly ok: false; readonly failure: DpopFailure };

const MAX_PROOF_LENGTH = 4096;

interface PublicJwk {
  readonly kty: string;
  readonly crv: string;
  readonly x: string;
  readonly y?: string;
}

export function base64UrlEncode(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function base64UrlDecode(input: string): Uint8Array<ArrayBuffer> | null {
  if (!/^[A-Za-z0-9_-]*$/.test(input)) return null;
  const padded = input.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((input.length + 3) % 4);
  try {
    const binary = atob(padded);
    const out = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i);
    return out;
  } catch {
    return null;
  }
}

function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  const out = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(out).set(bytes);
  return out;
}

function decodeJsonSegment(segment: string): Record<string, unknown> | null {
  const bytes = base64UrlDecode(segment);
  if (!bytes) return null;
  try {
    const value: unknown = JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: false }).decode(bytes));
    return typeof value === "object" && value !== null && !Array.isArray(value)
      ? (value as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

/** `htu` comparison ignores query/fragment and treats ws(s) as http(s). */
export function normalizeHtu(raw: string): string | null {
  try {
    const url = new URL(raw);
    const protocol = url.protocol === "wss:" ? "https:" : url.protocol === "ws:" ? "http:" : url.protocol;
    if (protocol !== "https:" && protocol !== "http:") return null;
    return `${protocol}//${url.host.toLowerCase()}${url.pathname}`;
  } catch {
    return null;
  }
}

function parsePublicJwk(value: unknown): PublicJwk | null {
  if (typeof value !== "object" || value === null) return null;
  const jwk = value as Record<string, unknown>;
  if ("d" in jwk) return null; // never accept private key material
  const { kty, crv, x, y } = jwk;
  if (kty === "EC" && crv === "P-256" && typeof x === "string" && typeof y === "string") {
    return { kty, crv, x, y };
  }
  if (kty === "OKP" && crv === "Ed25519" && typeof x === "string") return { kty, crv, x };
  return null;
}

/** RFC 7638 JWK SHA-256 thumbprint, base64url (43 chars). */
export async function jwkThumbprint(jwk: PublicJwk): Promise<string> {
  const canonical =
    jwk.kty === "EC"
      ? `{"crv":${JSON.stringify(jwk.crv)},"kty":"EC","x":${JSON.stringify(jwk.x)},"y":${JSON.stringify(jwk.y ?? "")}}`
      : `{"crv":${JSON.stringify(jwk.crv)},"kty":"OKP","x":${JSON.stringify(jwk.x)}}`;
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(canonical));
  return base64UrlEncode(new Uint8Array(digest));
}

async function verifySignature(
  alg: string,
  jwk: PublicJwk,
  signature: ArrayBuffer,
  signingInput: ArrayBuffer,
): Promise<boolean> {
  const keyData = { kty: jwk.kty, crv: jwk.crv, x: jwk.x, ...(jwk.y !== undefined ? { y: jwk.y } : {}), ext: true };
  if (alg === "ES256") {
    if (jwk.kty !== "EC") return false;
    const key = await crypto.subtle.importKey("jwk", keyData, { name: "ECDSA", namedCurve: "P-256" }, false, [
      "verify",
    ]);
    return crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, signature, signingInput);
  }
  if (jwk.kty !== "OKP") return false;
  const key = await crypto.subtle.importKey("jwk", keyData, { name: "Ed25519" }, false, ["verify"]);
  return crypto.subtle.verify({ name: "Ed25519" }, key, signature, signingInput);
}

export async function verifyDpopProof(proof: string, options: DpopCheckOptions): Promise<DpopResult> {
  if (proof.length === 0 || proof.length > MAX_PROOF_LENGTH) return { ok: false, failure: "malformed" };
  const parts = proof.split(".");
  if (parts.length !== 3) return { ok: false, failure: "malformed" };
  const [headerSegment = "", payloadSegment = "", signatureSegment = ""] = parts;
  const header = decodeJsonSegment(headerSegment);
  const payload = decodeJsonSegment(payloadSegment);
  const signature = base64UrlDecode(signatureSegment);
  if (!header || !payload || !signature) return { ok: false, failure: "malformed" };

  if (header["typ"] !== "dpop+jwt") return { ok: false, failure: "malformed" };
  const alg = header["alg"];
  if (alg !== "ES256" && alg !== "EdDSA" && alg !== "Ed25519") return { ok: false, failure: "unsupported_alg" };
  const jwk = parsePublicJwk(header["jwk"]);
  if (!jwk) return { ok: false, failure: "bad_jwk" };

  let valid = false;
  try {
    const signingInput = toArrayBuffer(new TextEncoder().encode(`${headerSegment}.${payloadSegment}`));
    valid = await verifySignature(alg, jwk, toArrayBuffer(signature), signingInput);
  } catch {
    return { ok: false, failure: "bad_jwk" };
  }
  if (!valid) return { ok: false, failure: "bad_signature" };

  if (payload["htm"] !== options.method.toUpperCase()) return { ok: false, failure: "htm_mismatch" };
  const expectedHtu = normalizeHtu(options.url);
  const htu = typeof payload["htu"] === "string" ? normalizeHtu(payload["htu"]) : null;
  if (!expectedHtu || htu !== expectedHtu) return { ok: false, failure: "htu_mismatch" };

  const iat = payload["iat"];
  if (typeof iat !== "number" || !Number.isFinite(iat)) return { ok: false, failure: "stale" };
  const iatMs = Math.floor(iat * 1000);
  if (options.now - iatMs > options.maxAgeMs || iatMs - options.now > options.maxFutureSkewMs) {
    return { ok: false, failure: "stale" };
  }
  const jti = payload["jti"];
  if (typeof jti !== "string" || jti.length < 8 || jti.length > 128) return { ok: false, failure: "bad_jti" };

  return { ok: true, proof: { jkt: await jwkThumbprint(jwk), jti, iatMs } };
}
