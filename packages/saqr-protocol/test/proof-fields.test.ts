import { expect, it } from "vitest";
import { base64UrlDecode, base64UrlEncode, toArrayBuffer, utf8 } from "../src/bytes.js";
import { createDpopProof, normalizeHtu, verifyDpopProof, type DpopSigner } from "../src/dpop.js";

const options = { method: "GET", url: "https://relay.example/path", now: 10000, maxAgeMs: 100, maxFutureSkewMs: 100 };

async function signer(): Promise<DpopSigner> {
  const pair = await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"]) as CryptoKeyPair;
  const { x } = await crypto.subtle.exportKey("jwk", pair.publicKey);
  return {
    alg: "EdDSA", publicJwk: { kty: "OKP", crv: "Ed25519", x: x! },
    sign: async data => new Uint8Array(await crypto.subtle.sign("Ed25519", pair.privateKey, toArrayBuffer(data))),
  };
}

it("reads a signed proof without optional channel bindings", async () => {
  const key = await signer();
  const proof = await createDpopProof(key, { method: "get", url: options.url, jti: "test-proof-1", nowMs: options.now });
  const payload = JSON.parse(new TextDecoder().decode(base64UrlDecode(proof.split(".")[1]!)!));
  expect(payload).toEqual({ htm: "GET", htu: options.url, iat: 10, jti: "test-proof-1" });
  expect(await verifyDpopProof(proof, options)).toMatchObject({ ok: true, proof: { jti: "test-proof-1", iatMs: options.now } });
  expect(normalizeHtu("ws://localhost/path?q=1")).toBe("http://localhost/path");
  expect(normalizeHtu("")).toBeNull();
});

it("classifies malformed, unsupported and inconsistent proof fields", async () => {
  const key = await signer();
  const header = { alg: "EdDSA", jwk: key.publicJwk, typ: "dpop+jwt" };
  const payload = { htm: "GET", htu: options.url, iat: 10, jti: "test-proof-1" };
  const segment = (value: unknown) => base64UrlEncode(utf8(JSON.stringify(value)));
  for (const [head, body, failure] of [
    [[], payload, "malformed"], [{ ...header, alg: "unknown" }, payload, "unsupported_alg"],
    [{ ...header, jwk: null }, payload, "bad_jwk"], [{ ...header, jwk: { kty: "unknown" } }, payload, "bad_jwk"],
    [{ ...header, alg: "ES256" }, payload, "bad_signature"],
    [{ ...header, jwk: { kty: "EC", crv: "P-256", x: "x", y: "y" } }, payload, "bad_signature"],
    [header, { ...payload, htu: null }, "htu_mismatch"], [header, { ...payload, iat: null }, "stale"],
  ] as const) {
    const input = segment(head) + "." + segment(body);
    const signature = await key.sign(utf8(input));
    expect(await verifyDpopProof(input + "." + base64UrlEncode(signature), options)).toEqual({ ok: false, failure });
  }
  expect(await verifyDpopProof("", options)).toEqual({ ok: false, failure: "malformed" });
});

it("rejects key material that cannot be imported by WebCrypto", async () => {
  const segment = (value: unknown) => base64UrlEncode(utf8(JSON.stringify(value)));
  const header = { typ: "dpop+jwt", alg: "EdDSA", jwk: { kty: "OKP", crv: "Ed25519", x: "AA" } };
  const result = await verifyDpopProof([segment(header), segment({}), "AA"].join("."), options);
  expect(result).toEqual({ ok: false, failure: "bad_jwk" });
});
