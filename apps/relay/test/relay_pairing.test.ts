/**
 * AC9 — relay pairing path: QR relay hint → provisional attach → opaque
 * pairing transcript (Noise IK messages, SAS computed on the endpoints) →
 * host approval delivered through the DO → device session established.
 * Runs against the production-shaped Worker + DO code paths.
 */
import { describe, expect, it } from "vitest";

import { buildRelayHint, pairingConnectUrl, parseRelayHint } from "@tamma/saqr-protocol/relay-hint";
import { bytesEqual, fakeCiphertext, makeFrame } from "./harness/frames.js";
import { makeKey } from "./harness/keys.js";
import { RelayHarness } from "./harness/runtime.js";
import { deviceFrame, startHost } from "./harness/scenario.js";

const HANDLE = "pairing-handle-0123456789abcdef";

describe("AC9 relay pairing path", () => {
  it("runs the full pairing transcript over the relay and establishes a device session", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);

    // Host opens a single-use, five-minute pairing intent and renders the QR hint.
    await s.host.sendControl({ t: "pairing.open", pairingHandle: HANDLE, ttlMs: 5 * 60_000 });
    expect(s.host.lastControl("pairing.ok")).toMatchObject({ state: "open" });
    const hint = buildRelayHint(h.origin, s.hostId, HANDLE);
    const scanned = parseRelayHint(JSON.parse(JSON.stringify(hint)));
    expect(scanned).toEqual(hint);
    expect(new URL(pairingConnectUrl(hint)).searchParams.get("role")).toBe("pairing");

    // Phone generates its DPoP key and attaches provisionally (identified by its key thumbprint).
    const phoneKey = await makeKey();
    const provisional = await h.mustConnect({ role: "pairing", hostId: s.hostId, key: phoneKey, pairingHandle: HANDLE });
    expect(provisional.lastControl("hello")).toMatchObject({ role: "pairing", hostOnline: true });

    // Transcript: msg1 (phone→host), msg2 (host→phone), confirm (phone→host). All opaque.
    const pairingFrame = (canary: string) =>
      makeFrame({ hostId: s.hostId, deviceId: phoneKey.jkt, frameType: "pairing" }, fakeCiphertext(canary));
    const msg1 = pairingFrame("noise-ik-msg1");
    await provisional.send(msg1);
    const msg2 = pairingFrame("noise-ik-msg2");
    await s.host.send(msg2);
    const confirm = pairingFrame("sas-confirm");
    await provisional.send(confirm);

    expect(s.host.frames()).toHaveLength(2);
    expect(bytesEqual(s.host.frames()[0] as ArrayBuffer, msg1)).toBe(true);
    expect(bytesEqual(s.host.frames()[1] as ArrayBuffer, confirm)).toBe(true);
    expect(provisional.frames()).toHaveLength(1);
    expect(bytesEqual(provisional.frames()[0] as ArrayBuffer, msg2)).toBe(true);

    // Provisional sockets may only carry pairing frames.
    await provisional.send(makeFrame({ hostId: s.hostId, deviceId: phoneKey.jkt, frameType: "command" }, new Uint8Array(8)));
    expect(provisional.errors().map((e) => e.code)).toEqual(["FRAME_TYPE_NOT_ALLOWED"]);

    // Desktop user checks the SAS and approves: the DO consumes the intent + activates the device atomically.
    await s.host.sendControl({ t: "pairing.approve", pairingHandle: HANDLE, deviceId: "phone-paired-01", jkt: phoneKey.jkt });
    expect(s.host.lastControl("pairing.ok")).toMatchObject({ state: "approved" });
    expect(provisional.lastControl("pairing.approved")).toEqual({ t: "pairing.approved", deviceId: "phone-paired-01" });
    expect(provisional.closed?.code).toBe(1000);

    // Session established: the phone reconnects as a device and its frames reach the host.
    const phone = await h.mustConnect({ role: "device", hostId: s.hostId, key: phoneKey, deviceId: "phone-paired-01" });
    const command = deviceFrame(s, "phone-paired-01");
    await phone.send(command.frame);
    expect(bytesEqual(s.host.frames()[2] as ArrayBuffer, command.frame)).toBe(true);

    // The handle is single-use.
    const reuse = await h.connect({ role: "pairing", hostId: s.hostId, key: await makeKey(), pairingHandle: HANDLE });
    expect(reuse).toMatchObject({ ok: false, status: 403, code: "PAIRING_UNAVAILABLE" });
  });

  it("refuses unknown, expired and over-attempted pairing handles, and pairing while the host is offline", async () => {
    const h = new RelayHarness({ limits: { maxPairingAttemptsPerIntent: 2 } });
    const s = await startHost(h);
    const unknown = await h.connect({ role: "pairing", hostId: s.hostId, key: await makeKey(), pairingHandle: HANDLE });
    expect(unknown).toMatchObject({ ok: false, code: "PAIRING_UNAVAILABLE" });

    await s.host.sendControl({ t: "pairing.open", pairingHandle: HANDLE, ttlMs: 60_000 });
    await h.mustConnect({ role: "pairing", hostId: s.hostId, key: await makeKey(), pairingHandle: HANDLE });
    await h.mustConnect({ role: "pairing", hostId: s.hostId, key: await makeKey(), pairingHandle: HANDLE });
    const third = await h.connect({ role: "pairing", hostId: s.hostId, key: await makeKey(), pairingHandle: HANDLE });
    expect(third).toMatchObject({ ok: false, code: "PAIRING_UNAVAILABLE" });

    const other = "pairing-handle-fedcba9876543210";
    await s.host.sendControl({ t: "pairing.open", pairingHandle: other, ttlMs: 60_000 });
    await h.advance(60_001);
    const expired = await h.connect({ role: "pairing", hostId: s.hostId, key: await makeKey(), pairingHandle: other });
    expect(expired).toMatchObject({ ok: false, code: "PAIRING_UNAVAILABLE" });

    const third2 = "pairing-handle-aaaabbbbccccdddd";
    await s.host.sendControl({ t: "pairing.open", pairingHandle: third2, ttlMs: 60_000 });
    await s.host.close();
    const offline = await h.connect({ role: "pairing", hostId: s.hostId, key: await makeKey(), pairingHandle: third2 });
    expect(offline).toMatchObject({ ok: false, status: 503, code: "HOST_OFFLINE" });
  });

  it("rejects pairing intents longer than five minutes and relay hints without TLS", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await s.host.sendControl({ t: "pairing.open", pairingHandle: HANDLE, ttlMs: 10 * 60_000 });
    expect(s.host.errors()[0]?.code).toBe("MALFORMED_CONTROL");
    expect(() => buildRelayHint("http://relay.example.test", s.hostId, HANDLE)).toThrow(TypeError);
    expect(parseRelayHint({ v: 1, url: `ws://relay.example.test/v1/hosts/${s.hostId}/connect`, pairingHandle: HANDLE })).toBeNull();
  });

  it("a provisional device cannot address frames as another key", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await s.host.sendControl({ t: "pairing.open", pairingHandle: HANDLE, ttlMs: 60_000 });
    const phoneKey = await makeKey();
    const other = await makeKey();
    const provisional = await h.mustConnect({ role: "pairing", hostId: s.hostId, key: phoneKey, pairingHandle: HANDLE });
    await provisional.send(makeFrame({ hostId: s.hostId, deviceId: other.jkt, frameType: "pairing" }, new Uint8Array(8)));
    expect(provisional.errors()[0]?.code).toBe("ROUTING_MISMATCH");
    expect(s.host.frames()).toHaveLength(0);
  });
});
