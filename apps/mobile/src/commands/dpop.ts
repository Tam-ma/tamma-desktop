/**
 * RFC 9449 DPoP proof construction for phone → host/relay requests.
 *
 * The private key never leaves the platform keystore: `DpopSigner` is backed
 * by the Secure Enclave / Android Keystore on device (D7-1) and by WebCrypto
 * under test. The proof format is exactly what `apps/relay/src/dpop.ts`
 * verifies (typ `dpop+jwt`, ES256/EdDSA, embedded public JWK, htm/htu/iat/jti).
 */

import { base64UrlEncode, utf8 } from "../core/bytes";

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
  /** Access-token hash when a bound token rides along. */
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
  if (input.ath !== undefined) payload["ath"] = input.ath;
  const signingInput = `${base64UrlEncode(utf8(JSON.stringify(header)))}.${base64UrlEncode(utf8(JSON.stringify(payload)))}`;
  const signature = await signer.sign(utf8(signingInput));
  return `${signingInput}.${base64UrlEncode(signature)}`;
}
