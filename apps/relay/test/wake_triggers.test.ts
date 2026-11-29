/** AC8 — content-free wake triggers: `{ wakeCode }` only, rate-limited per host. */
import { describe, expect, it } from "vitest";

import { buildWakePayload, httpPushTrigger } from "@tamma/saqr-relay/push";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, deviceFrame, registerDevice, startHost } from "./harness/scenario.js";

const CANARY = "CANARY-WAKE-PROMPT-fix the login bug in auth.ts";

describe("AC8 content-free wake triggers", () => {
  it("emits exactly one {wakeCode} trigger per cooldown window when holdable frames arrive for an offline host", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.sendControl({ t: "wake.register", endpointRef: "fcm:token-ref-42", wakeCode: "wk_opaque_7f3a9c" });
    expect(s.host.lastControl("wake.ok")).toEqual({ t: "wake.ok", registered: true });
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");

    for (let i = 0; i < 5; i += 1) await phone.send(deviceFrame(s, "phone-001", { canary: CANARY }).frame);
    expect(h.wakes).toHaveLength(1);
    await h.advance(61_000);
    await phone.send(deviceFrame(s, "phone-001", { canary: CANARY }).frame);
    expect(h.wakes).toHaveLength(2);

    for (const wake of h.wakes) {
      // Packet inspection: the payload is exactly { wakeCode } — no content of any kind.
      expect(Object.keys(wake.payload)).toEqual(["wakeCode"]);
      expect(wake.payload).toEqual({ wakeCode: "wk_opaque_7f3a9c" });
      expect(wake.raw).toBe('{"wakeCode":"wk_opaque_7f3a9c"}');
      expect(wake.raw).not.toContain("CANARY");
      expect(wake.route).toEqual({ endpointRef: "fcm:token-ref-42" });
    }
    const c = h.counters(s.hostId);
    expect(c["wake_sent"]).toBe(2);
    expect(c["wake_suppressed"]).toBe(4);
  });

  it("does not wake for non-holdable frames or when the host is online", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.sendControl({ t: "wake.register", endpointRef: "fcm:token-ref-42", wakeCode: "wk_opaque_7f3a9c" });
    const phone = await connectDevice(s, "phone-001");
    await phone.send(deviceFrame(s, "phone-001").frame); // host online → forwarded, no wake
    await s.host.close();
    await phone.send(deviceFrame(s, "phone-001", { holdable: false, frameType: "stream" }).frame);
    expect(h.wakes).toHaveLength(0);
  });

  it("a failing push channel is counted and never blocks or loses the held frame", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.sendControl({ t: "wake.register", endpointRef: "fcm:token-ref-42", wakeCode: "wk_opaque_7f3a9c" });
    await s.host.close();
    const phone = await connectDevice(s, "phone-001");
    h.failNextWake = true;
    await phone.send(deviceFrame(s, "phone-001").frame);
    expect(phone.lastControl("hold.receipt").state).toBe("held");
    expect(h.counters(s.hostId)["wake_failed"]).toBe(1);
  });

  it("refuses non-opaque wake codes (the relay cannot be made to carry text)", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await s.host.sendControl({ t: "wake.register", endpointRef: "fcm:ref", wakeCode: "Your build failed: auth.ts" });
    expect(s.host.errors()[0]?.code).toBe("MALFORMED_CONTROL");
    expect(() => buildWakePayload("hello world")).toThrow(TypeError);
  });

  it("the HTTP push channel posts only {endpointRef, payload:{wakeCode}} to the gateway", async () => {
    const calls: { url: string; body: string; auth: string | null }[] = [];
    const fakeFetch = (async (url: string, init: RequestInit) => {
      calls.push({ url, body: String(init.body), auth: new Headers(init.headers).get("authorization") });
      return new Response(null, { status: 202 });
    }) as unknown as typeof fetch;
    const channel = httpPushTrigger("https://push.example.test/wake", "test-token-not-real", fakeFetch);
    await channel.trigger({ endpointRef: "apns:ref-1" }, buildWakePayload("wk_opaque_123456"));
    expect(calls).toEqual([
      {
        url: "https://push.example.test/wake",
        body: '{"endpointRef":"apns:ref-1","payload":{"wakeCode":"wk_opaque_123456"}}',
        auth: "Bearer test-token-not-real",
      },
    ]);
  });
});
