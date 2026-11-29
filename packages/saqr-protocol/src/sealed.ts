/**
 * Sealed offline envelope v1 — the XChaCha20-Poly1305 body of a holdable relay
 * frame (MOBILE-REMOTE §3, §5). Byte-compatible with the Rust
 * `tamma_saqr::sealed` module (pinned by `fixtures/saqr-vectors.v1.json`).
 *
 * ```
 * sealed body (after the envelope v1 routing header)
 * offset  size  field
 * 0       2     magic "TS" (0x54 0x53)
 * 2       1     sealed version (1)
 * 3       1     purpose (1 phone-to-host, 2 host-to-phone, 3 local-storage)
 * 4       4     epoch (u32 BE)
 * 8       8     expiresAt (unix ms, u64 BE)
 * 16      24    nonce (fresh 192-bit random per encryption)
 * 40      ...   XChaCha20-Poly1305 ciphertext ‖ tag
 * ```
 *
 * - Key: HKDF-SHA256(ikm = per-device/per-epoch envelope secret, salt
 *   "tamma-saqr/envelope/v1", info "tamma-saqr/v1/<purpose>\0<hostId>\0<deviceId>\0" ‖ epoch_be32).
 * - AAD: "tamma-saqr/sealed/v1\0" ‖ purpose ‖ epoch_be32 ‖ expiresAt_be64 ‖ u16be(len) ‖ header bytes.
 *
 * ENDPOINT-ONLY: this module derives keys and opens envelopes. The relay must
 * never import it (enforced by the relay opacity gate); it is deliberately not
 * re-exported from the package root.
 */

import { toArrayBuffer, utf8 } from "./bytes.js";
import { decodeEnvelopeHeader, encodeEnvelope, encodeHeader, ENVELOPE_PREFIX_BYTES, type FrameHeader } from "./envelope.js";

export const SEALED_MAGIC_0 = 0x54; // "T"
export const SEALED_MAGIC_1 = 0x53; // "S"
export const SEALED_VERSION = 1;
export const SEALED_PREFIX_BYTES = 40;
export const SEALED_NONCE_BYTES = 24;
const TAG_BYTES = 16;
/** Envelopes may not claim an expiry further out than the 24 h hold TTL (+ 5 min skew). */
export const MAX_ENVELOPE_TTL_MS = 24 * 60 * 60 * 1000 + 5 * 60 * 1000;

export const SEALED_PURPOSES = ["phone-to-host", "host-to-phone", "local-storage"] as const;
export type SealedPurpose = (typeof SEALED_PURPOSES)[number];

const PURPOSE_CODE: Readonly<Record<SealedPurpose, number>> = Object.freeze({
  "phone-to-host": 1,
  "host-to-phone": 2,
  "local-storage": 3,
});

export interface SealedScope {
  readonly purpose: SealedPurpose;
  readonly hostId: string;
  readonly deviceId: string;
  readonly epoch: number;
}

/** XChaCha20-Poly1305 primitive, injected (native module on device, @noble/ciphers in tests). */
export interface XChaChaAead {
  seal(key: Uint8Array, nonce: Uint8Array, plaintext: Uint8Array, aad: Uint8Array): Uint8Array | Promise<Uint8Array>;
  /** Must throw on authentication failure. */
  open(key: Uint8Array, nonce: Uint8Array, ciphertext: Uint8Array, aad: Uint8Array): Uint8Array | Promise<Uint8Array>;
}

function u32be(v: number): Uint8Array {
  const out = new Uint8Array(4);
  new DataView(out.buffer).setUint32(0, v >>> 0, false);
  return out;
}

function u64be(v: number): Uint8Array {
  const out = new Uint8Array(8);
  new DataView(out.buffer).setBigUint64(0, BigInt(v), false);
  return out;
}

function concat(parts: readonly Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.byteLength, 0));
  let o = 0;
  for (const p of parts) {
    out.set(p, o);
    o += p.byteLength;
  }
  return out;
}

/** HKDF-SHA256 info string for a scope. */
export function envelopeKeyInfo(scope: SealedScope): Uint8Array {
  return concat([
    utf8(`tamma-saqr/v1/${scope.purpose}\0${scope.hostId}\0${scope.deviceId}\0`),
    u32be(scope.epoch),
  ]);
}

/** WebCrypto HKDF-SHA256 derivation of the scoped 32-byte envelope key. */
export async function deriveEnvelopeKey(secret: Uint8Array, scope: SealedScope): Promise<Uint8Array> {
  const ikm = await crypto.subtle.importKey("raw", toArrayBuffer(secret), "HKDF", false, ["deriveBits"]);
  const bits = await crypto.subtle.deriveBits(
    { name: "HKDF", hash: "SHA-256", salt: toArrayBuffer(utf8("tamma-saqr/envelope/v1")), info: toArrayBuffer(envelopeKeyInfo(scope)) },
    ikm,
    256,
  );
  return new Uint8Array(bits);
}

/** The associated data binding routing header, purpose, epoch and expiry. */
export function sealedAad(headerBytes: Uint8Array, purpose: SealedPurpose, epoch: number, expiresAt: number): Uint8Array {
  const len = new Uint8Array([(headerBytes.byteLength >>> 8) & 0xff, headerBytes.byteLength & 0xff]);
  return concat([utf8("tamma-saqr/sealed/v1\0"), new Uint8Array([PURPOSE_CODE[purpose]]), u32be(epoch), u64be(expiresAt), len, headerBytes]);
}

export interface SealedFrame {
  readonly header: FrameHeader;
  readonly headerBytes: Uint8Array;
  readonly purpose: SealedPurpose;
  readonly epoch: number;
  readonly expiresAt: number;
  readonly nonce: Uint8Array;
  readonly ciphertext: Uint8Array;
}

export type SealedParseResult =
  | { readonly ok: true; readonly frame: SealedFrame }
  | { readonly ok: false; readonly code: "MALFORMED_FRAME" | "NOT_HOLDABLE" | "FRAME_TOO_LARGE" | "ENVELOPE_MALFORMED" };

/** Parse a relay frame carrying a sealed body (no decryption). */
export function parseSealedFrame(frame: Uint8Array): SealedParseResult {
  const buffer = toArrayBuffer(frame);
  const header = decodeEnvelopeHeader(buffer);
  if (!header.ok) return header;
  const headerLength = ((frame[3] ?? 0) << 8) | (frame[4] ?? 0);
  const headerBytes = frame.slice(ENVELOPE_PREFIX_BYTES, ENVELOPE_PREFIX_BYTES + headerLength);
  const body = frame.slice(ENVELOPE_PREFIX_BYTES + headerLength);
  if (body.byteLength < SEALED_PREFIX_BYTES + TAG_BYTES || body[0] !== SEALED_MAGIC_0 || body[1] !== SEALED_MAGIC_1 || body[2] !== SEALED_VERSION) {
    return { ok: false, code: "ENVELOPE_MALFORMED" };
  }
  const purpose = SEALED_PURPOSES[(body[3] ?? 0) - 1];
  if (!purpose) return { ok: false, code: "ENVELOPE_MALFORMED" };
  const view = new DataView(body.buffer, body.byteOffset, body.byteLength);
  const expires = view.getBigUint64(8, false);
  if (expires > BigInt(Number.MAX_SAFE_INTEGER)) return { ok: false, code: "ENVELOPE_MALFORMED" };
  return {
    ok: true,
    frame: {
      header: header.header,
      headerBytes,
      purpose,
      epoch: view.getUint32(4, false),
      expiresAt: Number(expires),
      nonce: body.slice(16, 40),
      ciphertext: body.slice(40),
    },
  };
}

export interface SealInput {
  readonly secret: Uint8Array;
  readonly header: FrameHeader;
  readonly purpose: SealedPurpose;
  readonly epoch: number;
  readonly expiresAt: number;
  readonly plaintext: Uint8Array;
  /** Only for pinned vectors; production callers omit it (fresh random nonce). */
  readonly nonce?: Uint8Array;
}

/** Seal a payload into a complete relay frame (envelope v1 + sealed body). */
export async function sealEnvelope(aead: XChaChaAead, input: SealInput): Promise<Uint8Array> {
  const nonce = input.nonce ?? crypto.getRandomValues(new Uint8Array(SEALED_NONCE_BYTES));
  if (nonce.byteLength !== SEALED_NONCE_BYTES) throw new RangeError("XChaCha20 nonces are 24 bytes");
  const headerBytes = encodeHeader(input.header);
  const key = await deriveEnvelopeKey(input.secret, {
    purpose: input.purpose,
    hostId: input.header.hostId,
    deviceId: input.header.deviceId,
    epoch: input.epoch,
  });
  const ciphertext = await aead.seal(key, nonce, input.plaintext, sealedAad(headerBytes, input.purpose, input.epoch, input.expiresAt));
  const body = concat([
    new Uint8Array([SEALED_MAGIC_0, SEALED_MAGIC_1, SEALED_VERSION, PURPOSE_CODE[input.purpose]]),
    u32be(input.epoch),
    u64be(input.expiresAt),
    nonce,
    ciphertext,
  ]);
  return encodeEnvelope(input.header, body);
}

export type OpenResult =
  | { readonly ok: true; readonly plaintext: Uint8Array; readonly frame: SealedFrame }
  | { readonly ok: false; readonly code: "ENVELOPE_MALFORMED" | "ENVELOPE_EXPIRED" | "ENVELOPE_AUTH_FAILED" | "MALFORMED_FRAME" | "NOT_HOLDABLE" | "FRAME_TOO_LARGE" };

/** Check expiry, derive the scoped key and authenticate + decrypt. */
export async function openEnvelope(aead: XChaChaAead, secret: Uint8Array, frame: Uint8Array, nowMs: number): Promise<OpenResult> {
  const parsed = parseSealedFrame(frame);
  if (!parsed.ok) return parsed;
  const f = parsed.frame;
  if (f.expiresAt <= nowMs) return { ok: false, code: "ENVELOPE_EXPIRED" };
  if (f.expiresAt - nowMs > MAX_ENVELOPE_TTL_MS) return { ok: false, code: "ENVELOPE_MALFORMED" };
  const key = await deriveEnvelopeKey(secret, { purpose: f.purpose, hostId: f.header.hostId, deviceId: f.header.deviceId, epoch: f.epoch });
  try {
    const plaintext = await aead.open(key, f.nonce, f.ciphertext, sealedAad(f.headerBytes, f.purpose, f.epoch, f.expiresAt));
    return { ok: true, plaintext, frame: f };
  } catch {
    return { ok: false, code: "ENVELOPE_AUTH_FAILED" };
  }
}
