/**
 * Canonical MAC framing shared with the Rust `tamma-lawh` crate: HMAC-SHA256 over each part
 * prefixed by its big-endian u64 byte length, so `["ab","c"]` and `["a","bc"]` never collide.
 * Uses WebCrypto only (Workers, browsers and Node >= 22 share it).
 */

const encoder = new TextEncoder();

export type Bytes = Uint8Array<ArrayBuffer>;

export function utf8(text: string): Bytes {
  return encoder.encode(text) as Bytes;
}

export function frame(parts: readonly (string | Uint8Array)[]): Bytes {
  const chunks = parts.map((p) => (typeof p === "string" ? utf8(p) : p));
  const total = chunks.reduce((n, c) => n + 8 + c.byteLength, 0);
  const out = new Uint8Array(total);
  const view = new DataView(out.buffer);
  let at = 0;
  for (const c of chunks) {
    view.setBigUint64(at, BigInt(c.byteLength), false);
    out.set(c, at + 8);
    at += 8 + c.byteLength;
  }
  return out;
}

export async function hmacKey(raw: Uint8Array): Promise<CryptoKey> {
  if (raw.byteLength < 32) throw new RangeError("MAC keys must be at least 32 bytes");
  return crypto.subtle.importKey("raw", new Uint8Array(raw), { name: "HMAC", hash: "SHA-256" }, false, ["sign", "verify"]);
}

export async function mac(key: CryptoKey, parts: readonly (string | Uint8Array)[]): Promise<Bytes> {
  return new Uint8Array(await crypto.subtle.sign("HMAC", key, frame(parts)));
}

export function toHex(bytes: Uint8Array): string {
  let out = "";
  for (const b of bytes) out += b.toString(16).padStart(2, "0");
  return out;
}

export function fromHex(hex: string): Bytes | null {
  if (hex.length % 2 !== 0 || !/^[0-9a-f]*$/.test(hex)) return null;
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i += 1) out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return out;
}

/** Constant-time comparison of equal-length byte strings. */
export function ctEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false;
  let diff = 0;
  for (let i = 0; i < a.byteLength; i += 1) diff |= (a[i] ?? 0) ^ (b[i] ?? 0);
  return diff === 0;
}

/**
 * Per-tenant key derivation identical to Rust `derive_tenant_keys`: HKDF-SHA256 with salt
 * `tamma-lawh/tenant/v1|<tenant>|<epoch>` and info `<purpose>|<tenant>|<epoch>`.
 */
export const KEY_PURPOSES = ["lawh/v1/contentKey", "lawh/v1/pepper", "lawh/v1/liveKey", "lawh/v1/storageWrapKey"] as const;
export type KeyPurpose = (typeof KEY_PURPOSES)[number];

export async function deriveTenantKey(seed: Uint8Array, tenantId: string, epoch: number, purpose: KeyPurpose): Promise<Bytes> {
  const base = await crypto.subtle.importKey("raw", new Uint8Array(seed), "HKDF", false, ["deriveBits"]);
  const bits = await crypto.subtle.deriveBits(
    { name: "HKDF", hash: "SHA-256", salt: utf8(`tamma-lawh/tenant/v1|${tenantId}|${epoch}`), info: utf8(`${purpose}|${tenantId}|${epoch}`) },
    base,
    256,
  );
  return new Uint8Array(bits);
}

export function b64url(bytes: Uint8Array): string {
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  const b64 = btoa(bin).replace(/\+/g, "-").replace(/\//g, "_");
  let end = b64.length;
  while (end > 0 && b64[end - 1] === "=") end -= 1;
  return b64.slice(0, end);
}

export function fromB64url(text: string): Bytes | null {
  if (!/^[A-Za-z0-9_-]*$/.test(text)) return null;
  try {
    const bin = atob(text.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (text.length % 4)) % 4));
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i += 1) out[i] = bin.charCodeAt(i);
    return out;
  } catch {
    return null;
  }
}
