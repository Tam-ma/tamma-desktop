/**
 * Four-character short authentication string (UX §2.2, MOBILE-REMOTE §2.3).
 * Byte-for-byte the Rust `tamma_saqr::sas` derivation (pinned by the shared
 * cross-language vectors in `fixtures/saqr-vectors.v1.json`).
 *
 * Derived from the pairing transcript — host key fingerprints, both device
 * keys, the invitation and the session nonce — so a key-substitution attack
 * yields a different code on each screen. 20 bits rendered in Crockford
 * base32 (no I, L, O, U), e.g. "4K72"; typed entry tolerates O→0 and I/L→1.
 */

import { utf8, type Sha256 } from "./bytes.js";

export const SAS_ALPHABET = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
export const SAS_LENGTH = 4;

export interface SasTranscript {
  readonly hostSigningFingerprint: string;
  readonly hostNoiseFingerprint: string;
  /** RFC 7638 thumbprint of the phone's DPoP key. */
  readonly deviceJkt: string;
  readonly deviceNoiseFingerprint: string;
  readonly invitation: string;
  readonly nonce: string;
}

export function canonicalTranscript(t: SasTranscript): string {
  return [
    "tamma-sas/v1",
    t.hostSigningFingerprint,
    t.hostNoiseFingerprint,
    t.deviceJkt,
    t.deviceNoiseFingerprint,
    t.invitation,
    t.nonce,
  ].join("\n");
}

export async function deriveSas(transcript: SasTranscript, sha256: Sha256): Promise<string> {
  const digest = await sha256(utf8(canonicalTranscript(transcript)));
  const bits = (((digest[0] ?? 0) << 16) | ((digest[1] ?? 0) << 8) | (digest[2] ?? 0)) >>> 4; // top 20 bits
  let out = "";
  for (let i = SAS_LENGTH - 1; i >= 0; i -= 1) out += SAS_ALPHABET[(bits >> (i * 5)) & 31];
  return out;
}

/** Normalise typed input per Crockford decoding rules. */
export function normalizeSas(input: string): string {
  return input
    .toUpperCase()
    .replace(/[\s-]/g, "")
    .replace(/O/g, "0")
    .replace(/[IL]/g, "1");
}

export function sasMatches(expected: string, typed: string): boolean {
  const a = normalizeSas(expected);
  const b = normalizeSas(typed);
  if (a.length !== SAS_LENGTH || b.length !== SAS_LENGTH) return false;
  let diff = 0;
  for (let i = 0; i < SAS_LENGTH; i += 1) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}
