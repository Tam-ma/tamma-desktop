import { afterEach, expect, it, vi } from "vitest";
import { handleApp, provisionTenant } from "../src/app-worker.js";
import { handleContent } from "../src/content-worker.js";
import { LiveDO, INTERNAL } from "../src/live-do.js";
import { WS_OPEN } from "../src/runtime.js";
import { issueSession } from "../src/session.js";
import { APP, SEED, FakeSocket, FakeState, harness } from "./harness/runtime.js";

afterEach(() => vi.unstubAllGlobals());
const page = "/api/t/work/p/project/pages/home";

async function tenant() {
  const h = harness();
  await provisionTenant(h.env, "work", "editor");
  const session = await issueSession(SEED, { account: "editor", tenantId: "work", expiresAt: 200 });
  const headers = { authorization: "Bearer " + session, origin: APP, "sec-fetch-site": "same-origin" };
  const call = (path: string, method = "GET", body?: string) => handleApp(new Request(APP + path, {
    method, headers, ...(body === undefined ? {} : { body }),
  }), h.env, { now: 100 });
  return { h, call };
}

it("stores base64 uploads byte-for-byte and serves the same metadata for a HEAD request", async () => {
  const { h, call } = await tenant();
  const publication = await call(page + "/versions", "POST", JSON.stringify({
    files: [{ path: "index.html", contentBase64: "YWJj" }],
  }));
  expect(publication.status).toBe(200);
  const { url } = await (await call(page + "/content-url", "POST")).json();
  const read = (method: string) => handleContent(new Request(url, { method, headers: { "sec-fetch-dest": "iframe" } }), h.env, { now: 100 });
  const head = await read("HEAD");
  expect(head.status).toBe(200);
  expect(head.headers.get("content-type")).toContain("text/html");
  expect(await head.text()).toBe("");
  expect(await (await read("GET")).text()).toBe("abc");
  h.r2.objects.clear();
  expect((await read("GET")).status).toBe(404);
});

it.each([
  ["/api/unknown", "GET", undefined, 404], ["/api/t/work", "GET", undefined, 404],
  ["/api/t/work/members", "GET", undefined, 405], ["/api/t/work/members", "POST", "{", 400],
  ["/api/t/work/p/project/live", "GET", undefined, 400], [page, "POST", "{}", 405],
  [page + "/versions", "POST", "{}", 400], [page + "/versions", "POST", '{"files":[null]}', 400],
  [page + "/versions", "POST", '{"files":[{"path":"index.html","contentBase64":"?"}]}', 400],
  [page + "/answers", "POST", "[]", 400], [page + "/comments", "POST", "null", 400],
  [page + "/content-url", "POST", "{}", 404],
] as const)("checks %s with method %s and body %s", async (path, method, body, status) => {
  const { h, call } = await tenant();
  const response = await call(path, method, body);
  expect(response.status).toBe(status);
  expect(await response.json()).toEqual({ error: ({ 400: "BAD_REQUEST", 404: "NOT_FOUND", 405: "METHOD_NOT_ALLOWED" })[status] });
  expect(h.r2.objects.size).toBe(0);
});

it("accepts the server half and returns the client half of a Workers WebSocketPair", async () => {
  const { env } = harness();
  const state = new FakeState();
  const live = new LiveDO(state, env);
  const request = () => new Request("https://live.internal/connect", { headers: {
    [INTERNAL.tenant]: "team", [INTERNAL.project]: "project", [INTERNAL.subject]: "reader", [INTERNAL.generation]: "1",
  } });
  await expect(live.fetch(request())).rejects.toThrow("WebSocketPair is not available");
  const client = new FakeSocket();
  const server = new FakeSocket();
  vi.stubGlobal("WebSocketPair", class { 0 = client; 1 = server; });
  // Node's Response rejects 101. Model the Workers response extension at this boundary.
  vi.stubGlobal("Response", class { constructor(_body: null, init: object) { Object.assign(this, init); } });
  const upgrade = await live.fetch(request());
  expect(upgrade).toMatchObject({ status: 101, webSocket: client });
  expect(state.getWebSockets("g:1")).toEqual([server]);
  expect(server.readyState).toBe(WS_OPEN);
  expect(server.deserializeAttachment()).toEqual({ s: "reader", g: 1 });
});

it("fences stale sockets while retaining current sockets for the next hint", async () => {
  const { lives, sockets } = harness();
  const live = lives.instance("test");
  const call = (path: string, data?: unknown, headers?: Record<string, string>) => live.fetch(new Request("https://live.internal/" + path, {
    method: data === undefined ? "GET" : "POST", ...(data === undefined ? {} : { body: JSON.stringify(data) }), headers: headers ?? {},
  }));
  expect((await call("connect")).status).toBe(404);
  expect((await call("hint")).status).toBe(400);
  expect((await call("hint", { seq: 0.5 })).status).toBe(400);
  expect((await call("fence", {})).status).toBe(400);
  expect((await call("other", {})).status).toBe(404);
  for (const generation of ["1", "2"]) {
    expect((await call("connect", undefined, { [INTERNAL.subject]: "reader", [INTERNAL.generation]: generation })).status).toBe(200);
  }
  expect(await (await call("fence", { grantGeneration: 2 })).json()).toEqual({ fence: 2, closed: 1 });
  expect((await call("connect", undefined, { [INTERNAL.subject]: "reader", [INTERNAL.generation]: "1" })).status).toBe(404);
  expect(await (await call("hint", { seq: 5 })).json()).toEqual({ sent: 1 });
  expect(sockets[0]?.received).toEqual([]);
  expect(sockets[1]?.received).toEqual(['{"type":"hint","seq":5}']);
});

it("reads query sessions while rejecting missing sessions and incorrect origins", async () => {
  const { env } = harness();
  expect((await provisionTenant(env, "", "editor")).status).toBe(400);
  await provisionTenant(env, "work", "editor");
  const token = await issueSession(SEED, { account: "editor", tenantId: "work", expiresAt: 200 });
  for (const [url, status] of [[APP + page, 401], ["https://other.example/healthz", 404],
    [APP + "/api/t/work/p/none/live?session=" + token, 404]] as const) {
    expect((await handleApp(new Request(url, { headers: { upgrade: "websocket" } }), env, { now: 100 })).status).toBe(status);
  }
});

it("returns the uniform missing-content response for inactive epochs and unsupported methods, and propagates storage outages", async () => {
  const { h, call } = await tenant();
  await call(page + "/versions", "POST", JSON.stringify({ files: [{ path: "index.html", content: "page" }] }));
  const { url } = await (await call(page + "/content-url", "POST")).json();
  const read = (link: string, method = "GET") => handleContent(new Request(link, { method, headers: { "sec-fetch-dest": "iframe" } }), h.env, { now: 100 });
  expect((await read(url, "PUT")).status).toBe(404);
  expect((await read(url.replace("/s/v1.1.", "/s/v1.2."))).status).toBe(404);
  const { R2PathError } = await import("../src/r2-paths.js");
  const get = vi.spyOn(h.r2, "get");
  get.mockRejectedValueOnce(new R2PathError()).mockRejectedValueOnce(new Error("storage offline"));
  expect((await read(url)).status).toBe(404);
  await expect(read(url)).rejects.toThrow("storage offline");
});

it("rejects unsupported file names and enforces the combined version size limit", async () => {
  const { checkManifest, MAX_FILE_BYTES } = await import("../src/manifest.js");
  for (const [path, reason] of [["README", "LAWH.MIME.UNSUPPORTED"], ["bad\nname.txt", "LAWH.PATH.INVALID"]] as const) {
    expect(await checkManifest([{ path, bytes: new Uint8Array() }])).toMatchObject({ ok: false, reason });
  }
  const bytes = new Uint8Array(MAX_FILE_BYTES).fill(32);
  const files = ["index.html", "a.txt", "b.txt", "c.txt"].map(path => ({ path, bytes }));
  files.push({ path: "d.txt", bytes: bytes.subarray(0, 1) });
  expect(await checkManifest(files)).toEqual({ ok: false, code: "TOO_LARGE", reason: "LAWH.VERSION.TOO_LARGE" });
});

it("drops malformed session representations before resolving a tenant", async () => {
  const { verifySession } = await import("../src/session.js");
  for (const token of [null, ".", "a.b.c", "x." + "a".repeat(1024), "?.AA", "AA.?", "ew.AA", "e30.AA"]) {
    expect(await verifySession(SEED, token, 100)).toBeNull();
  }
});

it("allows a read without fetch metadata and removes membership when the role is omitted", async () => {
  const { humanWriteAllowed } = await import("../src/origin.js");
  expect(humanWriteAllowed(new Request(APP), APP)).toBe(true);
  const { call } = await tenant();
  const path = "/api/t/work/members";
  await call(path, "POST", JSON.stringify({ account: "reader", role: "viewer" }));
  const revoke = await call(path, "POST", JSON.stringify({ account: "reader" }));
  expect(await revoke.json()).toEqual({ grantGeneration: 3 });
});

it("skips inactive attachments when sending a live hint", async () => {
  const h = harness();
  const key = "project";
  const live = h.lives.instance(key);
  const ws = new FakeSocket();
  h.lives.states.get(key)!.acceptWebSocket(ws);
  const result = await live.fetch(new Request("https://live.internal/hint", { method: "POST", body: '{"seq":2}' }));
  expect(await result.json()).toEqual({ sent: 0 });
  expect(ws.received).toEqual([]);
});
