import { describe, expect, it } from "vitest";

import { deriveTenantKey, hmacKey, mac, toHex } from "../src/crypto.js";
import { MAX_TTL_MS, contentCanonical, parseVersionPath, signVersionUrl, verifyVersionUrl, type VersionCoordinates } from "../src/signed-url.js";

const raw = Uint8Array.from({ length: 32 }, (_, i) => i);
const coords: VersionCoordinates = { tenantId: "tn_a", projectId: "pj_b", pageId: "pg_c", version: 3 };
const now = 1_800_000_000_000 - MAX_TTL_MS;

describe("cross-language vectors (pinned in tamma-lawh crypto.rs)", () => {
  it("framed HMAC matches Rust", async () => {
    const key = await hmacKey(raw);
    const sig = await mac(key, [contentCanonical(coords, 1_800_000_000_000, 1, "lawh-content", 7)]);
    expect(toHex(sig)).toBe("e04fac977d162362ce16da92277cb703980cba93c7ff94bf13a68d455be2bda0");
  });
  it("HKDF tenant content key matches Rust", async () => {
    const k = await deriveTenantKey(new Uint8Array(32).fill(9), "tn_a", 1, "lawh/v1/contentKey");
    expect(toHex(k)).toBe("136c4c27965fa64948ea02e144906b2d3181aebfd9f101391ce197ac9c56dbc5");
  });
});

describe("signed version URLs", () => {
  const opts = { now, ttlMs: MAX_TTL_MS, keyEpoch: 1, audience: "lawh-content", grantGeneration: 7 };

  async function setup() {
    const key = await hmacKey(raw);
    const signed = await signVersionUrl(key, coords, opts);
    const verify = (c: VersionCoordinates, token: string, over: Partial<{ now: number; audience: string; grantGeneration: number }> = {}) =>
      verifyVersionUrl(c, token, {
        now: over.now ?? now,
        audience: over.audience ?? "lawh-content",
        grantGeneration: over.grantGeneration ?? 7,
        keyFor: async (epoch) => (epoch === 1 ? key : null),
      });
    return { signed, verify };
  }

  it("round-trips and binds every coordinate", async () => {
    const { signed, verify } = await setup();
    expect(signed.path).toBe("/v/tn_a/pj_b/pg_c/3/index.html");
    expect(signed.token.startsWith("v1.1.1800000000000.7.")).toBe(true);
    expect(await verify(coords, signed.token)).toBe(true);
    for (const c of [
      { ...coords, tenantId: "tn_b" },
      { ...coords, projectId: "pj_x" },
      { ...coords, pageId: "pg_x" },
      { ...coords, version: 4 },
    ]) {
      expect(await verify(c, signed.token)).toBe(false);
    }
  });

  it("rejects tampering, expiry, audience, revocation and retired epochs", async () => {
    const { signed, verify } = await setup();
    const [v, epoch, expiry, grant, sig] = signed.token.split(".") as [string, string, string, string, string];
    const variants = [
      `${v}.${epoch}.${Number(expiry) + 1}.${grant}.${sig}`,
      `${v}.${epoch}.${expiry}.${Number(grant) + 1}.${sig}`,
      `${v}.2.${expiry}.${grant}.${sig}`,
      `${v}.${epoch}.${expiry}.${grant}.${"0".repeat(64)}`,
      `v2.${epoch}.${expiry}.${grant}.${sig}`,
      `${signed.token}.extra`,
      "",
    ];
    for (const t of variants) expect(await verify(coords, t)).toBe(false);
    expect(await verify(coords, signed.token, { now: Number(expiry) })).toBe(false);
    expect(await verify(coords, signed.token, { audience: "other" })).toBe(false);
    expect(await verify(coords, signed.token, { grantGeneration: 8 })).toBe(false);
  });

  it("caps lifetime at four hours", async () => {
    const key = await hmacKey(raw);
    await expect(signVersionUrl(key, coords, { ...opts, ttlMs: MAX_TTL_MS + 1 })).rejects.toThrow(RangeError);
    await expect(signVersionUrl(key, coords, { ...opts, ttlMs: 0 })).rejects.toThrow(RangeError);
  });

  it("parses only exact version paths", () => {
    expect(parseVersionPath("/v/tn_a/pj_b/pg_c/3/assets/app.css")).toMatchObject({ ...coords, file: "assets/app.css" });
    for (const bad of [
      "/v/tn_a/pj_b/pg_c/3/../x",
      "/v/tn_a/pj_b/pg_c/3/a//b",
      "/v/tn_a/pj_b/pg_c/0/index.html",
      "/v/TN/pj_b/pg_c/3/index.html",
      "/v/tn_a/pj_b/pg_c/3/_lawh/meta.json",
      "/v/tn_a/pj_b/pg_c/3/a\\b",
      "/x/tn_a/pj_b/pg_c/3/index.html",
    ]) {
      expect(parseVersionPath(bad)).toBeNull();
    }
  });
});
