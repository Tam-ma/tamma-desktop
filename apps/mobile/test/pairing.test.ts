import { describe, expect, it } from "vitest";

import { PAIRING_TTL_MS, parsePairingQr } from "../src/pairing/qr";
import { deriveSas, normalizeSas, SAS_ALPHABET, sasMatches, type SasTranscript } from "@tamma/saqr-protocol/sas";
import { PairingSession } from "../src/pairing/session";
import { buildPairingVM } from "../src/surfaces/settings";
import { fakeClock, sha256, T0 } from "./support/doubles";

const HFP = "A".repeat(43);
const NFP = "B".repeat(43);
const qr = (overrides: Record<string, string> = {}, now = T0) => {
  const params = { v: "1", host: "host_demo_0123456789abcdef", hfp: HFP, nfp: NFP, inv: "invitation-token-0123456789", exp: String(now + PAIRING_TTL_MS), r: "lan:192.168.1.20:7443,ts:workstation.tailnet.example:7443,relay:wss://relay.example/v1", ...overrides };
  return `tamma://pair?${Object.entries(params).map(([k, v]) => `${k}=${encodeURIComponent(v)}`).join("&")}`;
};

describe("QR invitation", () => {
  it("parses the five-minute invitation with untrusted route hints", () => {
    const r = parsePairingQr(qr(), T0);
    expect(r.ok).toBe(true);
    if (!r.ok) return;
    expect(r.invitation.routes.map((h) => [h.kind, h.trusted])).toEqual([
      ["lan", false],
      ["tailscale", false],
      ["relay", false],
    ]);
  });

  it("refuses expired, foreign, damaged, ambiguous and far-future codes", () => {
    expect(parsePairingQr(qr({ exp: String(T0 - 1) }), T0)).toEqual({ ok: false, error: "expired" });
    expect(parsePairingQr("https://example.com/pair", T0)).toEqual({ ok: false, error: "not-a-pairing-code" });
    expect(parsePairingQr(qr({ v: "2" }), T0)).toEqual({ ok: false, error: "unsupported-version" });
    expect(parsePairingQr(qr({ hfp: "short" }), T0)).toEqual({ ok: false, error: "malformed" });
    expect(parsePairingQr(`${qr()}&v=1`, T0)).toEqual({ ok: false, error: "malformed" });
    expect(parsePairingQr(qr({ exp: String(T0 + 60 * 60_000) }), T0)).toEqual({ ok: false, error: "malformed" });
    expect(parsePairingQr(qr({ r: "carrier-pigeon:coop" }), T0)).toEqual({ ok: false, error: "malformed" });
  });
});

describe("4-character SAS", () => {
  const transcript: SasTranscript = { hostSigningFingerprint: HFP, hostNoiseFingerprint: NFP, deviceJkt: "J".repeat(43), deviceNoiseFingerprint: "N".repeat(43), invitation: "inv", nonce: "n1" };

  it("is 4 Crockford chars, deterministic for the transcript", async () => {
    const a = await deriveSas(transcript, sha256);
    expect(a).toMatch(/^[0-9A-HJKMNP-TV-Z]{4}$/);
    expect([...a].every((c) => SAS_ALPHABET.includes(c))).toBe(true);
    expect(await deriveSas(transcript, sha256)).toBe(a);
  });

  it("changes when a key is substituted (MITM shows different codes)", async () => {
    const a = await deriveSas(transcript, sha256);
    const swapped = await deriveSas({ ...transcript, hostNoiseFingerprint: "C".repeat(43) }, sha256);
    const otherDevice = await deriveSas({ ...transcript, deviceJkt: "K".repeat(43) }, sha256);
    expect(new Set([a, swapped, otherDevice]).size).toBe(3);
  });

  it("tolerates typed O/I/L and spacing", () => {
    expect(normalizeSas("4k-7 2")).toBe("4K72");
    expect(sasMatches("4K10", "4kio")).toBe(true);
    expect(sasMatches("4K72", "4K73")).toBe(false);
    expect(sasMatches("4K72", "4K7")).toBe(false);
  });
});

describe("pairing session", () => {
  function session() {
    const clock = fakeClock();
    let n = 0;
    const s = new PairingSession({
      now: clock.now,
      sha256,
      newNonce: () => `nonce-${++n}`,
      generateDeviceKeys: async () => ({ deviceId: "device_phone_0001", jkt: "J".repeat(43), noiseFingerprint: "N".repeat(43) }),
    });
    return { s, clock };
  }

  it("scan → keys → SAS compare → host approval → paired", async () => {
    const { s } = session();
    expect(s.scan(qr()).stage).toBe("scanned");
    const comparing = await s.prepareKeys();
    expect(comparing.stage).toBe("comparing");
    if (comparing.stage !== "comparing") return;
    expect(buildPairingVM(comparing).controls.map((c) => c.id)).toEqual(["pairing:sas-match", "pairing:sas-mismatch"]);
    expect(s.confirmSas({ typed: comparing.sas.toLowerCase() }).stage).toBe("awaiting-approval");
    const paired = s.hostVerdict("approved");
    expect(paired).toMatchObject({ stage: "paired", hostId: "host_demo_0123456789abcdef" });
    expect(s.markRevoked()).toMatchObject({ stage: "revoked" });
    expect(buildPairingVM(s.stage).instructions).toBe("This device was revoked — re-pair to continue.");
  });

  it("a SAS mismatch is terminal and the invitation cannot be replayed", async () => {
    const { s } = session();
    s.scan(qr());
    await s.prepareKeys();
    expect(s.confirmSas(false)).toEqual({ stage: "failed", reason: "sas-mismatch" });
    s.reset();
    expect(s.scan(qr())).toEqual({ stage: "failed", reason: "invitation-used" });
  });

  it("expires after five minutes before approval and reports the host's rejection plainly", async () => {
    const { s, clock } = session();
    s.scan(qr());
    await s.prepareKeys();
    clock.advance(PAIRING_TTL_MS);
    expect(s.tick()).toEqual({ stage: "failed", reason: "expired" });
    expect(buildPairingVM(s.stage).instructions).toMatch(/expired/);

    const second = session().s;
    second.scan(qr({ inv: "another-invitation-000000" }));
    await second.prepareKeys();
    second.confirmSas(true);
    expect(second.hostVerdict("rejected")).toEqual({ stage: "failed", reason: "rejected-by-host" });
  });
});
