import { expect, it } from "vitest";
import worker, { handleRequest } from "../src/worker.js";
import { HostRelayDO, INTERNAL_HEADERS as H } from "@tamma/saqr-relay/host-do";
import { silentLogger } from "@tamma/saqr-relay/logger";
import { RelayStore } from "@tamma/saqr-relay/storage";
import { FakeDurableObjectState, RelayHarness } from "./harness/runtime.js";
import { makeKey, makeDpopProof } from "./harness/keys.js";
import { startHost } from "./harness/scenario.js";

it("validates method, role and options before opening a socket", async () => {
  const h = new RelayHarness();
  const key = await makeKey();
  const url = h.connectUrl({ role: "host", hostId: key.jkt });
  for (const [path, method, code] of [[h.origin + "/v1/privacy", "POST", "METHOD_NOT_ALLOWED"],
    [url, "POST", "METHOD_NOT_ALLOWED"], [url.split("?")[0]!, "GET", "BAD_REQUEST"]] as const) {
    const r = await handleRequest(new Request(path, { method, headers: { upgrade: "websocket" } }), h.env, { now: h.now });
    expect((await r.json()).error.code).toBe(code);
  }
  expect(await h.connect({ role: "host", hostId: key.jkt, key, allowlistGeneration: -1 })).toMatchObject({ code: "BAD_REQUEST" });
  expect(await h.connect({ role: "pairing", hostId: key.jkt, key })).toMatchObject({ code: "BAD_REQUEST" });
  expect(h.slots.size).toBe(0);
});

it("uses the public origin behind a proxy and translates a binding outage to an internal error", async () => {
  const h = new RelayHarness();
  const key = await makeKey();
  const path = "/v1/hosts/" + key.jkt + "/connect";
  const publicOrigin = "https://published.example";
  const url = h.origin + path + "?role=host";
  const proof = await makeDpopProof(key, "GET", publicOrigin + path, h.now);
  const request = new Request(url, { headers: { upgrade: "websocket", dpop: proof } });
  expect((await handleRequest(request, { ...h.env, RELAY_PUBLIC_ORIGIN: publicOrigin }, { now: h.now })).status).toBe(101);
  const response = await worker.fetch(request, { ...h.env, INGRESS_RATE_LIMITER: { async limit() { throw new Error("binding unavailable"); } } });
  expect(response.status).toBe(500);
  expect((await response.json()).error.code).toBe("INTERNAL");
});

it("rejects incomplete internal handoffs and keeps an unbound database unclaimed", async () => {
  const h = new RelayHarness();
  const state = new FakeDurableObjectState();
  const store = new RelayStore(state.sql);
  store.migrate();
  const object = new HostRelayDO(state, h.env, { logger: silentLogger, autoResponsePair: null });
  expect(state.autoResponse).toBeNull();
  const headers = { [H.hostId]: "old-host-name", [H.role]: "device", [H.jkt]: "device", [H.jti]: "session" };
  for (const [fields, code] of [[{}, "BAD_REQUEST"], [headers, "DEVICE_UNKNOWN"]] as const) {
    const response = await object.fetch(new Request("https://relay.internal/connect", { headers: fields }));
    expect((await response.json()).error.code).toBe(code);
  }
  expect(store.getMeta("host_id")).toBeNull();
  expect(store.loadCounters()).toMatchObject({ do_starts: 1 });
});

it("validates role-specific internal handoffs after the host has bound the object", async () => {
  const h = new RelayHarness();
  const s = await startHost(h);
  const obj = h.instanceFor(s.host.slot);
  for (const [role, jkt, code] of [["unknown", s.hostId, "BAD_REQUEST"], ["host", "different", "HOST_KEY_MISMATCH"],
    ["device", "device", "BAD_REQUEST"], ["pairing", "phone", "BAD_REQUEST"]] as const) {
    const r = await obj.fetch(new Request("https://relay.internal/connect", { headers: {
      [H.hostId]: s.hostId, [H.role]: role, [H.jkt]: jkt, [H.jti]: "unused-jti",
    } }));
    expect((await r.json()).error.code).toBe(code);
  }
});
