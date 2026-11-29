import { describe, expect, it } from "vitest";

import { normalizeHtu, verifyDpopProof } from "@tamma/saqr-protocol/dpop";
import { makeDpopProof, makeKey } from "./harness/keys.js";

const URL_ = "https://relay.example.test/v1/hosts/abc/connect?role=device";
const NOW = Date.UTC(2026, 10, 28, 12);
const opts = { method: "GET", url: URL_, now: NOW, maxAgeMs: 300_000, maxFutureSkewMs: 60_000 };

describe("edge DPoP proof check", () => {
  it("accepts a valid ES256 and Ed25519 proof and returns the RFC 7638 thumbprint", async () => {
    for (const alg of ["ES256", "EdDSA"] as const) {
      const key = await makeKey(alg);
      const result = await verifyDpopProof(await makeDpopProof(key, "GET", URL_, NOW), opts);
      expect(result.ok).toBe(true);
      if (result.ok) expect(result.proof.jkt).toBe(key.jkt);
    }
  });

  it("refuses tampered signatures, wrong htm/htu, stale iat, private JWKs and wrong typ", async () => {
    const key = await makeKey();
    const failure = async (o: Parameters<typeof makeDpopProof>[4]) => {
      const r = await verifyDpopProof(await makeDpopProof(key, "GET", URL_, NOW, o), opts);
      return r.ok ? "ok" : r.failure;
    };
    expect(await failure({ tamperSignature: true })).toBe("bad_signature");
    expect(await failure({ htm: "POST" })).toBe("htm_mismatch");
    expect(await failure({ htu: "https://evil.example.test/v1/hosts/abc/connect" })).toBe("htu_mismatch");
    expect(await failure({ iatMs: NOW - 10 * 60_000 })).toBe("stale");
    expect(await failure({ iatMs: NOW + 5 * 60_000 })).toBe("stale");
    expect(await failure({ typ: "JWT" })).toBe("malformed");
    expect(await failure({ jwk: { ...key.publicJwk, d: "private" } })).toBe("bad_jwk");
    expect(await failure({ jti: "short" })).toBe("bad_jti");
    const r = await verifyDpopProof("not.a.jwt", opts);
    expect(r.ok).toBe(false);
  });

  it("treats wss:// htu as https:// and ignores the query string", () => {
    expect(normalizeHtu("wss://Relay.Example.Test/v1/x?role=host")).toBe("https://relay.example.test/v1/x");
    expect(normalizeHtu("ftp://x/y")).toBeNull();
  });
});
