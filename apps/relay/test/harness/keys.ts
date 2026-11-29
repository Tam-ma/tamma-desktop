/** DPoP test keys and proofs (RFC 9449 shape, ES256 or Ed25519). */
import { base64UrlEncode, jwkThumbprint } from "@tamma/saqr-protocol/dpop";

export interface TestKey {
  readonly alg: "ES256" | "EdDSA";
  readonly privateKey: CryptoKey;
  readonly publicJwk: { kty: string; crv: string; x: string; y?: string };
  readonly jkt: string;
}

export async function makeKey(alg: "ES256" | "EdDSA" = "ES256"): Promise<TestKey> {
  const pair = (
    alg === "ES256"
      ? await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"])
      : await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])
  ) as CryptoKeyPair;
  const jwk = await crypto.subtle.exportKey("jwk", pair.publicKey);
  const publicJwk =
    alg === "ES256"
      ? { kty: "EC", crv: "P-256", x: String(jwk.x), y: String(jwk.y) }
      : { kty: "OKP", crv: "Ed25519", x: String(jwk.x) };
  return { alg, privateKey: pair.privateKey, publicJwk, jkt: await jwkThumbprint(publicJwk) };
}

const enc = (value: unknown) => base64UrlEncode(new TextEncoder().encode(JSON.stringify(value)));

let jtiCounter = 0;
export function freshJti(): string {
  jtiCounter += 1;
  return `jti-${jtiCounter.toString().padStart(8, "0")}-${Math.random().toString(36).slice(2, 10)}`;
}

export interface ProofOverrides {
  readonly jti?: string;
  readonly iatMs?: number;
  readonly htu?: string;
  readonly htm?: string;
  readonly typ?: string;
  readonly jwk?: unknown;
  readonly tamperSignature?: boolean;
}

export async function makeDpopProof(
  key: TestKey,
  method: string,
  url: string,
  nowMs: number,
  overrides: ProofOverrides = {},
): Promise<string> {
  const header = { typ: overrides.typ ?? "dpop+jwt", alg: key.alg, jwk: overrides.jwk ?? key.publicJwk };
  const u = new URL(url);
  const payload = {
    htm: overrides.htm ?? method,
    htu: overrides.htu ?? `${u.protocol}//${u.host}${u.pathname}`,
    iat: Math.floor((overrides.iatMs ?? nowMs) / 1000),
    jti: overrides.jti ?? freshJti(),
  };
  const signingInput = `${enc(header)}.${enc(payload)}`;
  const signature = new Uint8Array(
    await crypto.subtle.sign(
      key.alg === "ES256" ? { name: "ECDSA", hash: "SHA-256" } : { name: "Ed25519" },
      key.privateKey,
      new TextEncoder().encode(signingInput),
    ),
  );
  if (overrides.tamperSignature) signature[0] = (signature[0] ?? 0) ^ 0xff;
  return `${signingInput}.${base64UrlEncode(signature)}`;
}
