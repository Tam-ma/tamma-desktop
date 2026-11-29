/**
 * Deterministic test doubles. Crypto doubles use Node's WebCrypto: they stand
 * in for the device keystore (DPoP) and the D7-2 Noise/XChaCha20 session
 * (frame AEAD) so envelopes, proofs and AAD binding are exercised for real.
 */

import type { DpopSigner } from "../../src/commands/dpop";
import type { Sha256 } from "../../src/core/bytes";
import type { LocalNotification } from "../../src/push/evaluate";
import type { LocalNotifier } from "../../src/push/wake";
import type { FrameCipher } from "../../src/transport/sealedChannel";
import type { RouteConnector, RouteSession } from "../../src/transport/routeManager";
import type { RouteKind } from "../../src/contracts/model";

const buf = (u8: Uint8Array): ArrayBuffer => {
  const out = new ArrayBuffer(u8.byteLength);
  new Uint8Array(out).set(u8);
  return out;
};

export const sha256: Sha256 = async (data) => new Uint8Array(await crypto.subtle.digest("SHA-256", buf(data)));

export async function es256Signer(): Promise<DpopSigner> {
  const pair = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]);
  const jwk = await crypto.subtle.exportKey("jwk", pair.publicKey);
  return {
    alg: "ES256",
    publicJwk: { kty: "EC", crv: "P-256", x: jwk.x ?? "", y: jwk.y ?? "" },
    sign: async (input) => new Uint8Array(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, pair.privateKey, buf(input))),
  };
}

/** AES-256-GCM with the routing header as AAD (stand-in for XChaCha20-Poly1305). */
export async function aeadCipher(): Promise<FrameCipher> {
  const key = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]);
  return {
    async seal(plaintext, aad) {
      const iv = crypto.getRandomValues(new Uint8Array(12));
      const ct = new Uint8Array(await crypto.subtle.encrypt({ name: "AES-GCM", iv, additionalData: buf(aad) }, key, buf(plaintext)));
      const out = new Uint8Array(12 + ct.byteLength);
      out.set(iv);
      out.set(ct, 12);
      return out;
    },
    async open(sealed, aad) {
      return new Uint8Array(
        await crypto.subtle.decrypt({ name: "AES-GCM", iv: buf(sealed.slice(0, 12)), additionalData: buf(aad) }, key, buf(sealed.slice(12))),
      );
    },
  };
}

/** mulberry32: reproducible bytes for UUIDv7 randomness. */
export function seededRandomBytes(seed = 7): (n: number) => Uint8Array {
  let a = seed >>> 0;
  const next = () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  return (n) => Uint8Array.from({ length: n }, () => Math.floor(next() * 256));
}

export interface FakeClock {
  now: () => number;
  advance(ms: number): void;
  set(ms: number): void;
}

/** 2026-11-28T14:02:00Z — so conflict notices read "14:02" in UTC. */
export const T0 = Date.UTC(2026, 10, 28, 14, 2, 0);

export function fakeClock(start = T0): FakeClock {
  let t = start;
  return {
    now: () => t,
    advance(ms) {
      t += ms;
    },
    set(ms) {
      t = ms;
    },
  };
}

export class RecordingNotifier implements LocalNotifier {
  readonly presented: LocalNotification[] = [];
  readonly dismissed: string[] = [];
  badge: number | null = null;
  async present(n: LocalNotification) {
    this.presented.push(n);
  }
  async dismiss(id: string) {
    this.dismissed.push(id);
  }
  async setBadge(count: number) {
    this.badge = count;
  }
}

export class FakeSession implements RouteSession {
  closed = false;
  #onClosed: ((reason: string) => void) | null = null;
  constructor(readonly kind: RouteKind) {}
  close() {
    this.closed = true;
  }
  onClosed(cb: (reason: string) => void) {
    this.#onClosed = cb;
  }
  drop(reason = "") {
    this.#onClosed?.(reason);
  }
}

/** A connector whose reachability the test flips. */
export class FakeConnector implements RouteConnector {
  reachable: boolean;
  attempts = 0;
  sessions: FakeSession[] = [];
  behaviour: "ok" | "revoked" | "hang" = "ok";
  constructor(readonly kind: RouteKind, reachable = true) {
    this.reachable = reachable;
  }
  async connect(): Promise<RouteSession> {
    this.attempts += 1;
    if (this.behaviour === "hang") return new Promise<RouteSession>(() => {});
    if (this.behaviour === "revoked") {
      const { DeviceRevokedError } = await import("../../src/transport/routeManager");
      throw new DeviceRevokedError();
    }
    if (!this.reachable) throw new Error(`${this.kind} unreachable`);
    const s = new FakeSession(this.kind);
    this.sessions.push(s);
    return s;
  }
  get last(): FakeSession | undefined {
    return this.sessions.at(-1);
  }
}
