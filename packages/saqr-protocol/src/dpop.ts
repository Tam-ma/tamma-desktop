/**
 * RFC 9449 DPoP proofs: the builder phones use and the relay's edge check.
 *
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

import { base64UrlDecode, base64UrlEncode, toArrayBuffer, utf8 } from "./bytes.js";

export { base64UrlDecode, base64UrlEncode };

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

interface VerifiableJwk {
  readonly kty: string;
  readonly crv: string;
  readonly x: string;
  readonly y?: string;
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

function parsePublicJwk(value: unknown): VerifiableJwk | null {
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
export async function jwkThumbprint(jwk: VerifiableJwk): Promise<string> {
  const canonical =
    jwk.kty === "EC"
      ? `{"crv":${JSON.stringify(jwk.crv)},"kty":"EC","x":${JSON.stringify(jwk.x)},"y":${JSON.stringify(jwk.y ?? "")}}`
      : `{"crv":${JSON.stringify(jwk.crv)},"kty":"OKP","x":${JSON.stringify(jwk.x)}}`;
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(canonical));
  return base64UrlEncode(new Uint8Array(digest));
}

async function verifySignature(
  alg: string,
  jwk: VerifiableJwk,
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

// ---------------------------------------------------------------------------
// Builder (phones / clients). Byte-identical to the Rust `tamma_saqr::dpop`
// builder for the same key and claims (Ed25519 is deterministic) — pinned by
// the shared cross-language vectors.
// ---------------------------------------------------------------------------

export type PublicJwk =
  | { readonly kty: "EC"; readonly crv: "P-256"; readonly x: string; readonly y: string }
  | { readonly kty: "OKP"; readonly crv: "Ed25519"; readonly x: string };

export interface DpopSigner {
  readonly alg: "ES256" | "EdDSA";
  readonly publicJwk: PublicJwk;
  /** JWS signature over `signingInput` (raw r||s for ES256). */
  sign(signingInput: Uint8Array): Promise<Uint8Array>;
}

export interface DpopProofInput {
  readonly method: string;
  readonly url: string;
  readonly nowMs: number;
  /** Unique per proof — never reuse a command id across retries. */
  readonly jti: string;
  /** Server-provided DPoP nonce (the host's per-session binding nonce). */
  readonly nonce?: string;
  /** Access-token / channel-binding hash when one rides along. */
  readonly ath?: string;
}

export async function createDpopProof(signer: DpopSigner, input: DpopProofInput): Promise<string> {
  const header = { typ: "dpop+jwt", alg: signer.alg, jwk: signer.publicJwk };
  const payload: Record<string, string | number> = {
    htm: input.method.toUpperCase(),
    htu: input.url,
    iat: Math.floor(input.nowMs / 1000),
    jti: input.jti,
  };
  if (input.nonce !== undefined) payload["nonce"] = input.nonce;
  if (input.ath !== undefined) payload["ath"] = input.ath;
  const signingInput = `${base64UrlEncode(utf8(JSON.stringify(header)))}.${base64UrlEncode(utf8(JSON.stringify(payload)))}`;
  const signature = await signer.sign(utf8(signingInput));
  return `${signingInput}.${base64UrlEncode(signature)}`;
}
