/**
 * Test-only Tamma seat issuer and Desktop device: mints Ed25519 Seat JWTs in the exact
 * tamma-desktop-web shape and DPoP proofs in the exact tamma-brain-client shape. Keys are
 * generated per run; nothing here is a real credential.
 */
import { b64url, utf8 } from "@tamma/lawh-viewer";

import type { FetchLike, SeatKeySet } from "../../src/seat-auth.js";

export const KEYS_URL = "https://id.tamma.example/.well-known/tamma-seat-keys.json";
export const ISSUER = "tamma-desktop-id";

async function keyPair(): Promise<CryptoKeyPair> {
  return (await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as CryptoKeyPair;
}

async function rawPublic(k: CryptoKey): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.exportKey("raw", k));
}

async function sign(k: CryptoKey, text: string): Promise<string> {
  return b64url(new Uint8Array(await crypto.subtle.sign({ name: "Ed25519" }, k, utf8(text))));
}

async function sha(text: Uint8Array): Promise<string> {
  return b64url(new Uint8Array(await crypto.subtle.digest("SHA-256", new Uint8Array(text))));
}

/** How the test issuer's key endpoint behaves. */
export type IssuerMode = "ok" | "down" | "redirect" | "huge" | "huge-streamed" | "no-issuer" | "throws";

export interface Issuer {
  readonly keySet: SeatKeySet;
  readonly fetchKeys: FetchLike;
  /** Count of key-set fetches (cache behaviour). */
  fetches: number;
  /** The request options of the last fetch. */
  lastInit: RequestInit | null;
  mode: IssuerMode;
  mint(o: { sub: string; tid: string; jkt: string; nowMs: number; ttlS?: number; iss?: string; aud?: string; kid?: string }): Promise<string>;
}

export async function issuer(): Promise<Issuer> {
  const pair = await keyPair();
  const pub = b64url(await rawPublic(pair.publicKey));
  const keySet: SeatKeySet = { issuer: ISSUER, audience: "tamma-brain", keys: [{ kid: "seat-1", public_key_b64url: pub }] };
  const document = () => ({ ...keySet, active_kid: "seat-1", keys: keySet.keys.map((k) => ({ ...k, alg: "EdDSA" })) });
  const out: Issuer = {
    keySet,
    fetches: 0,
    lastInit: null,
    mode: "ok",
    fetchKeys: async (url: string, init: RequestInit) => {
      out.fetches += 1;
      out.lastInit = init;
      const headers = { "content-type": "application/json" };
      if (url !== KEYS_URL) return new Response("{}", { status: 404, headers });
      switch (out.mode) {
        case "down":
          return new Response("{}", { status: 503, headers });
        case "throws":
          throw new TypeError("network down");
        case "redirect":
          return new Response(null, { status: 302, headers: { location: "https://elsewhere.example/keys.json" } });
        case "huge":
          return new Response(JSON.stringify({ ...document(), pad: "x".repeat(70 * 1024) }), { status: 200, headers });
        case "huge-streamed": {
          const chunk = new TextEncoder().encode(" ".repeat(16 * 1024));
          let left = 8;
          const body = new ReadableStream<Uint8Array>({
            pull(c) {
              if (left-- > 0) c.enqueue(chunk);
              else c.close();
            },
          });
          return new Response(body, { status: 200, headers });
        }
        case "no-issuer":
          return new Response(JSON.stringify({ ...document(), issuer: "" }), { status: 200, headers });
        default:
          return new Response(JSON.stringify(document()), { status: 200, headers });
      }
    },
    async mint(o) {
      const iat = Math.floor(o.nowMs / 1000);
      const header = b64url(utf8(JSON.stringify({ alg: "EdDSA", typ: "JWT", kid: o.kid ?? "seat-1" })));
      const claims = b64url(
        utf8(
          JSON.stringify({
            iss: o.iss ?? ISSUER, aud: o.aud ?? "tamma-brain", sub: o.sub, tid: o.tid, iat, nbf: iat, exp: iat + (o.ttlS ?? 900),
            seat_tier: "pro", tamma_ai_enabled: true, surface: "desktop", cnf: { jkt: o.jkt },
          }),
        ),
      );
      return `${header}.${claims}.${await sign(pair.privateKey, `${header}.${claims}`)}`;
    },
  };
  return out;
}

export interface Device {
  readonly publicKey: string;
  readonly jkt: string;
  proof(o: { method: string; path: string; bearer: string; nowMs: number; jti?: string }): Promise<string>;
}

let counter = 0;

export async function device(): Promise<Device> {
  const pair = await keyPair();
  const raw = await rawPublic(pair.publicKey);
  return {
    publicKey: b64url(raw),
    jkt: await sha(raw),
    async proof(o) {
      counter += 1;
      const body = b64url(
        utf8(
          JSON.stringify({
            htm: o.method.toUpperCase(), htu: o.path, iat_ms: o.nowMs, jti: o.jti ?? `jti${String(counter).padStart(8, "0")}${Math.random().toString(16).slice(2, 10)}`,
            device_id: "dev_test", ath: await sha(utf8(o.bearer)),
          }),
        ),
      );
      return `${body}.${await sign(pair.privateKey, body)}`;
    },
  };
}
