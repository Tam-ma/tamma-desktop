/** AC10 — ingress auth: DPoP refusal, allowlist enforcement, revocation, stale-mirror fail-closed. */
import { describe, expect, it } from "vitest";

import { INTERNAL_HEADERS } from "@tamma/saqr-relay/host-do";
import { freshJti, makeDpopProof, makeKey } from "./harness/keys.js";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, reconnectHost, registerDevice, startHost, syncAllowlist } from "./harness/scenario.js";

describe("AC10 ingress authentication and allowlist", () => {
  it("refuses requests with no DPoP proof (UNAUTHENTICATED) and invalid proofs (DPOP_INVALID)", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const key = s.devices.get("phone-001")!;
    const base = { role: "device", hostId: s.hostId, key, deviceId: "phone-001" } as const;

    expect(await h.connect({ ...base, proof: null })).toMatchObject({ ok: false, status: 401, code: "UNAUTHENTICATED" });
    for (const proofOverrides of [
      { tamperSignature: true },
      { htm: "POST" },
      { htu: "https://evil.example.test/v1/hosts/x/connect" },
      { iatMs: h.now - 3_600_000 },
    ]) {
      expect(await h.connect({ ...base, proofOverrides })).toMatchObject({ ok: false, status: 401, code: "DPOP_INVALID" });
    }
    expect(await h.connect({ ...base, proof: "garbage" })).toMatchObject({ ok: false, code: "DPOP_INVALID" });
  });

  it("refuses replayed DPoP proofs (jti cache in the host DO)", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const key = s.devices.get("phone-001")!;
    const url = h.connectUrl({ role: "device", hostId: s.hostId, deviceId: "phone-001" });
    const proof = await makeDpopProof(key, "GET", url, h.now, { jti: freshJti() });
    expect((await h.connect({ role: "device", hostId: s.hostId, key, deviceId: "phone-001", proof })).ok).toBe(true);
    expect(await h.connect({ role: "device", hostId: s.hostId, key, deviceId: "phone-001", proof })).toMatchObject({
      ok: false,
      status: 401,
      code: "DPOP_REPLAYED",
    });
  });

  it("refuses devices not in the host's registry and devices presenting the wrong key", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    const stranger = await makeKey();
    expect(await h.connect({ role: "device", hostId: s.hostId, key: stranger, deviceId: "phone-999" })).toMatchObject({
      ok: false,
      status: 403,
      code: "DEVICE_UNKNOWN",
    });
    // Valid proof, allowlisted id, but not the allowlisted key.
    expect(await h.connect({ role: "device", hostId: s.hostId, key: stranger, deviceId: "phone-001" })).toMatchObject({
      ok: false,
      code: "DEVICE_UNKNOWN",
    });
  });

  it("revocation closes live sockets, and reconnects are refused with HOST_REVOKED", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await registerDevice(s, "phone-002");
    const p1 = await connectDevice(s, "phone-001");
    const p2 = await connectDevice(s, "phone-002");
    await s.host.sendControl({ t: "allowlist.revoke", deviceId: "phone-001" });
    expect(p1.closed).toEqual({ code: 4003, reason: "HOST_REVOKED" });
    expect(p2.open).toBe(true);
    const again = await h.connect({ role: "device", hostId: s.hostId, key: s.devices.get("phone-001")!, deviceId: "phone-001" });
    expect(again).toMatchObject({ ok: false, status: 403, code: "HOST_REVOKED" });

    // Full-mirror sync semantics: removal revokes too.
    s.devices.delete("phone-001");
    s.devices.delete("phone-002");
    await syncAllowlist(s);
    expect(p2.closed?.code).toBe(4003);
    expect(s.host.lastControl("allowlist.ok")).toMatchObject({ devices: 0, revoked: 1 });
  });

  it("a stale allowlist mirror fails closed until the host re-confirms", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.close();
    // Host comes back claiming a newer registry generation than the DO mirrors.
    s.generation += 1;
    await reconnectHost(s);
    const refused = await h.connect({ role: "device", hostId: s.hostId, key: s.devices.get("phone-001")!, deviceId: "phone-001" });
    expect(refused).toMatchObject({ ok: false, status: 503, code: "ALLOWLIST_STALE" });
    s.generation -= 1;
    await syncAllowlist(s);
    expect((await h.connect({ role: "device", hostId: s.hostId, key: s.devices.get("phone-001")!, deviceId: "phone-001" })).ok).toBe(true);
  });

  it("host identity is self-certifying: only the key whose thumbprint is the host id can attach as host", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    const impostor = await makeKey();
    expect(await h.connect({ role: "host", hostId: s.hostId, key: impostor })).toMatchObject({
      ok: false,
      status: 403,
      code: "HOST_KEY_MISMATCH",
    });
  });

  it("client-supplied internal headers are stripped by the ingress", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    const stranger = await makeKey();
    const result = await h.connect({
      role: "device",
      hostId: s.hostId,
      key: stranger,
      deviceId: "phone-999",
      extraHeaders: { [INTERNAL_HEADERS.jkt]: s.hostKey.jkt, [INTERNAL_HEADERS.role]: "host" },
    });
    expect(result).toMatchObject({ ok: false, code: "DEVICE_UNKNOWN" });
  });

  it("routing/method/upgrade errors are typed", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    const key = await makeKey();
    expect(await h.connect({ role: "device", hostId: s.hostId, key, deviceId: "phone-001", upgrade: false })).toMatchObject({
      status: 426,
      code: "UPGRADE_REQUIRED",
    });
    expect(await h.connect({ role: "device", hostId: "bad!", key, deviceId: "phone-001" })).toMatchObject({ status: 400, code: "BAD_REQUEST" });
    expect(await h.connect({ role: "device", hostId: s.hostId, key })).toMatchObject({ status: 400, code: "BAD_REQUEST" });
    const { handleRequest } = await import("@tamma/saqr-relay/worker");
    const notFound = await handleRequest(new Request(`${h.origin}/nope`), h.env, { now: h.now });
    expect(notFound.status).toBe(404);
    const health = await handleRequest(new Request(`${h.origin}/healthz`), h.env, { now: h.now });
    expect(await health.json()).toEqual({ ok: true });
  });
});
