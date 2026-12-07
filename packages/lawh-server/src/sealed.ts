/**
 * Crypto-shredding for hosted Lawh's append-only records. Answer notes, comment bodies, the
 * person-identifying part of every feed entry and every idempotency receipt are stored sealed
 * (AES-256-GCM) under the key of the account they belong to. Each account key is wrapped by the
 * workspace key, and the workspace key by a key derived from the deployment seed and the tenant
 * id. Erasing an account deletes its key; erasing a workspace deletes every key. The rows are
 * hard-deleted as well, so even a copy of an old row that survived somewhere can no longer be
 * opened.
 *
 * Format: `s1.<base64url(iv ‖ ciphertext ‖ tag)>`. The additional data binds a value to its
 * tenant, key scope and purpose, so a sealed value never opens anywhere else.
 */

import { b64url } from "@tamma/lawh-viewer";

const PREFIX = "s1.";
const enc = new TextEncoder();
const dec = new TextDecoder();

function fromB64url(s: string): Uint8Array | null {
  try {
    const b64 = s.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((s.length + 3) % 4);
    const bin = atob(b64);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i += 1) out[i] = bin.charCodeAt(i);
    return out;
  } catch {
    return null;
  }
}

/** A standalone ArrayBuffer copy (WebCrypto's `BufferSource`). */
function buf(u: Uint8Array): ArrayBuffer {
  return u.slice().buffer as ArrayBuffer;
}

function hexBytes(hex: string): Uint8Array {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i += 1) out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return out;
}

export function isSealed(v: string): boolean {
  return v.startsWith(PREFIX);
}

/** The key-encryption key of one tenant (HKDF-SHA-256 over the deployment seed). */
export async function tenantKek(seedHex: string, tenantId: string): Promise<CryptoKey> {
  if (!/^[0-9a-f]{64}$/i.test(seedHex)) throw new Error("deployment seed is not configured");
  const ikm = await crypto.subtle.importKey("raw", buf(hexBytes(seedHex)), "HKDF", false, ["deriveKey"]);
  return crypto.subtle.deriveKey(
    { name: "HKDF", hash: "SHA-256", salt: enc.encode("tamma-lawh-data-kek/v1"), info: enc.encode(tenantId) },
    ikm,
    { name: "AES-GCM", length: 256 },
    false,
    ["encrypt", "decrypt"],
  );
}

export async function importDataKey(raw: Uint8Array): Promise<CryptoKey> {
  return crypto.subtle.importKey("raw", buf(raw), { name: "AES-GCM" }, false, ["encrypt", "decrypt"]);
}

export async function sealBytes(key: CryptoKey, plain: Uint8Array, aad: string): Promise<string> {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const ct = new Uint8Array(await crypto.subtle.encrypt({ name: "AES-GCM", iv, additionalData: enc.encode(aad) }, key, buf(plain)));
  const out = new Uint8Array(iv.length + ct.length);
  out.set(iv, 0);
  out.set(ct, iv.length);
  return PREFIX + b64url(out);
}

/** The plaintext bytes, or null when the key is gone, the value was tampered with or bound elsewhere. */
export async function openBytes(key: CryptoKey | null, sealed: string, aad: string): Promise<Uint8Array | null> {
  if (key === null || !isSealed(sealed)) return null;
  const raw = fromB64url(sealed.slice(PREFIX.length));
  if (!raw || raw.length < 12 + 16) return null;
  try {
    return new Uint8Array(await crypto.subtle.decrypt({ name: "AES-GCM", iv: buf(raw.subarray(0, 12)), additionalData: enc.encode(aad) }, key, buf(raw.subarray(12))));
  } catch {
    return null;
  }
}

export async function seal(key: CryptoKey, plain: string, aad: string): Promise<string> {
  return sealBytes(key, enc.encode(plain), aad);
}

/** Opens a sealed string. A value that was never sealed (written before sealing) is returned as is. */
export async function open(key: CryptoKey | null, value: string, aad: string): Promise<string | null> {
  if (!isSealed(value)) return value;
  const bytes = await openBytes(key, value, aad);
  return bytes === null ? null : dec.decode(bytes);
}
