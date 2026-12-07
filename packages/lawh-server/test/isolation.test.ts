/**
 * Cross-tenant A/B isolation for the hosted Reading Room: colliding slugs, identical bytes,
 * search-style tokens, sessions, signed links, live routing, R2 paths and the content
 * origin. Unknown and unauthorized resources must be byte-identical 404s.
 */
import { beforeEach, describe, expect, it } from "vitest";

import { handleApp, provisionTenant } from "../src/app-worker.js";
import { handleContent } from "../src/content-worker.js";
import { liveObjectName, REVOKED_CLOSE } from "../src/live-do.js";
import { blobKey, isTenantBlobKey, R2PathError, ScopedBucket } from "../src/r2-paths.js";
import { euStub } from "../src/runtime.js";
import { issueSession } from "../src/session.js";
import { APP, CONTENT, harness, SEED, type Harness } from "./harness/runtime.js";

const NOW = 1_800_000_000_000;
const html = (word: string) => `<!doctype html><html><head><link rel="stylesheet" href="app.css"></head><body><h1 id="intro">${word}</h1></body></html>`;

let h: Harness;
const session = (account: string, tenantId: string) => issueSession(SEED, { account, tenantId, expiresAt: NOW + 3_600_000 });

async function app(path: string, init: { method?: string; token?: string; body?: unknown; origin?: string | null; site?: string | null; headers?: Record<string, string> } = {}) {
  const method = init.method ?? (init.body === undefined ? "GET" : "POST");
  const headers: Record<string, string> = { ...(init.headers ?? {}) };
  if (init.token) headers["authorization"] = `Bearer ${init.token}`;
  if (method !== "GET") {
    if (init.origin !== null) headers["origin"] = init.origin ?? APP;
    if (init.site !== null) headers["sec-fetch-site"] = init.site ?? "same-origin";
  }
  const req = new Request(`${APP}${path}`, { method, headers, ...(init.body === undefined ? {} : { body: JSON.stringify(init.body) }) });
  return handleApp(req, h.env, { now: NOW });
}

async function content(url: string, dest: string | null = "iframe", now = NOW) {
  const headers: Record<string, string> = {};
  if (dest !== null) headers["sec-fetch-dest"] = dest;
  return handleContent(new Request(url, { headers }), h.env, { now });
}

async function seed(tenant: string, owner: string) {
  expect((await provisionTenant(h.env, tenant, owner)).status).toBe(200);
  const token = await session(owner, tenant);
  const pub = await app(`/api/t/${tenant}/p/site/pages/home/versions`, {
    token,
    body: {
      files: [
        { path: "index.html", content: html("zebra") },
        { path: "app.css", content: "h1{color:red}" },
      ],
      decisions: [{ key: "ship", question: "Ship?", options: ["yes", "no"] }],
    },
  });
  expect(pub.status).toBe(200);
  const out = (await pub.json()) as { pageId: string; projectId: string; version: number };
  return { tenant, owner, token, ...out };
}

beforeEach(() => {
  h = harness();
});

describe("version uploads", () => {
  it("removes new blobs if a later write fails", async () => {
    const a = await seed("tn_a", "alice");
    const bucket = new ScopedBucket(h.r2, a.tenant);
    const original = await bucket.list();
    const put = h.r2.put.bind(h.r2);
    let writes = 0;
    h.r2.put = async (key, bytes) => {
      if (++writes === 2) throw new Error("interrupted upload");
      return put(key, bytes);
    };
    await expect(app("/api/t/tn_a/p/site/pages/home/versions", {
      token: a.token,
      body: { files: [{ path: "index.html", content: "new page" }, { path: "notes.txt", content: "notes" }] },
    })).rejects.toThrow("interrupted upload");
    expect(await bucket.list()).toEqual(original);
  });

  it("resolves the canonical signed entry URL when the stored spelling differs", async () => {
    const a = await seed("tn_a", "alice");
    const page = "/api/t/tn_a/p/site/pages/home";
    const update = await app(page + "/versions", {
      token: a.token,
      body: { files: [{ path: "Index.html", content: "new page" }, { path: "App.css", content: "h1{}" }] },
    });
    expect(update.status).toBe(200);
    const { url } = await (await app(page + "/content-url", { token: a.token, body: {} })).json();
    expect(await (await content(url)).text()).toBe("new page");
    expect((await content(new URL("app.css", url).href, "style")).status).toBe(404);
    expect((await content(new URL("App.css", url).href, "style")).status).toBe(200);
  });
});

describe("tenant A vs tenant B", () => {
  it("keeps colliding slugs and identical bytes in separate tenants and objects", async () => {
    const a = await seed("tn_a", "alice");
    const b = await seed("tn_b", "carol");
    expect(a.pageId).not.toBe(b.pageId);
    const keys = [...h.r2.objects.keys()];
    const ka = keys.filter((k) => k.startsWith("tenants/tn_a/"));
    const kb = keys.filter((k) => k.startsWith("tenants/tn_b/"));
    expect(ka).toHaveLength(2);
    expect(kb).toHaveLength(2);
    expect(keys.every((k) => isTenantBlobKey("tn_a", k) || isTenantBlobKey("tn_b", k))).toBe(true);
    // Same sha256 directory name, different object ids: no cross-tenant dedup.
    const sha = (k: string) => k.split("/")[3];
    expect(new Set(ka.map(sha))).toEqual(new Set(kb.map(sha)));
    expect(ka.map((k) => k.split("/")[4])).not.toEqual(kb.map((k) => k.split("/")[4]));
  });

  it("answers unknown and cross-tenant resources with one identical 404", async () => {
    const a = await seed("tn_a", "alice");
    await seed("tn_b", "carol");
    const unknown = await app(`/api/t/tn_a/p/site/pages/nope`, { token: a.token });
    const unknownBody = await unknown.text();
    expect(unknown.status).toBe(404);
    const probes = [
      app(`/api/t/tn_b/p/site/pages/home`, { token: a.token }),
      app(`/api/t/tn_b/p/site/pages/home/answers`, { token: a.token, body: { decisionId: "x", optionId: "yes", expectedSeq: 0 } }),
      app(`/api/t/tn_b/p/site/pages/home/comments`, { token: a.token, body: { body: "hi" } }),
      app(`/api/t/tn_b/p/site/pages/home/content-url`, { token: a.token, body: {} }),
      app(`/api/t/tn_b/p/site/pages/home/versions`, { token: a.token, body: { files: [{ path: "index.html", content: "x" }] } }),
      app(`/api/t/tn_b/members`, { token: a.token, body: { account: "alice", role: "owner" } }),
      app(`/api/t/tn_b/p/site/live`, { token: a.token, headers: { upgrade: "websocket" } }),
      app(`/api/t/tn_unknown/p/site/pages/home`, { token: a.token }),
    ];
    for (const r of await Promise.all(probes)) {
      expect(r.status).toBe(404);
      expect(await r.text()).toBe(unknownBody);
    }
    // Non-members of a tenant (valid session for that tenant) also get the same 404.
    const mallory = await session("mallory", "tn_b");
    const r = await app(`/api/t/tn_b/p/site/pages/home`, { token: mallory });
    expect(r.status).toBe(404);
    expect(await r.text()).toBe(unknownBody);
    // No B objects were written by A's failed publish.
    expect([...h.r2.objects.keys()].filter((k) => k.startsWith("tenants/tn_b/"))).toHaveLength(2);
  });

  it("requires exact Origin and same-origin fetch metadata on human writes", async () => {
    const a = await seed("tn_a", "alice");
    const page = (await (await app(`/api/t/tn_a/p/site/pages/home`, { token: a.token })).json()) as { decisions: { decisionId: string }[] };
    const decisionId = page.decisions[0]?.decisionId;
    const body = { decisionId, optionId: "yes", expectedSeq: 0 };
    for (const [origin, site] of [
      [CONTENT, "same-site"],
      ["null", "cross-site"],
      [null, "same-origin"],
      [APP, null],
      [APP, "cross-site"],
      [`${APP}.evil.example`, "same-origin"],
      ["https://app.lawh.example:8443", "same-origin"],
    ] as const) {
      const r = await app(`/api/t/tn_a/p/site/pages/home/answers`, { token: a.token, body, origin, site });
      expect(r.status).toBe(403);
    }
    const ok = await app(`/api/t/tn_a/p/site/pages/home/answers`, { token: a.token, body });
    expect(ok.status).toBe(200);
    const stale = await app(`/api/t/tn_a/p/site/pages/home/answers`, { token: a.token, body });
    expect(stale.status).toBe(409);
  });

  it("refuses secret-bearing uploads and unsafe paths before writing R2", async () => {
    const a = await seed("tn_a", "alice");
    const before = h.r2.objects.size;
    const fake = ["sk", "ant", "api03", "q".repeat(24)].join("-");
    const leak = await app(`/api/t/tn_a/p/site/pages/leak/versions`, { token: a.token, body: { files: [{ path: "index.html", content: `<p>${fake}</p>` }] } });
    expect(leak.status).toBe(422);
    const leakBody = (await leak.json()) as Record<string, unknown>;
    expect(JSON.stringify(leakBody)).not.toContain(fake);
    for (const path of ["../x.html", "/abs.html", "_lawh/meta.json", "a\\b.html", "x.exe"]) {
      const r = await app(`/api/t/tn_a/p/site/pages/bad/versions`, { token: a.token, body: { files: [{ path: "index.html", content: "x" }, { path, content: "x" }] } });
      expect([400, 422]).toContain(r.status);
    }
    expect(h.r2.objects.size).toBe(before);
  });
});

describe("content origin", () => {
  async function signed(t: { tenant: string; token: string }) {
    const r = await app(`/api/t/${t.tenant}/p/site/pages/home/content-url`, { token: t.token, body: {} });
    expect(r.status).toBe(200);
    return ((await r.json()) as { url: string }).url;
  }

  it("serves signed frames and relative assets with strict headers", async () => {
    const a = await seed("tn_a", "alice");
    const url = await signed(a);
    expect(url.startsWith(`${CONTENT}/s/v1.`)).toBe(true);
    const r = await content(url);
    expect(r.status).toBe(200);
    expect(await r.text()).toContain("zebra");
    expect(r.headers.get("content-security-policy")).toContain(`frame-ancestors ${APP}`);
    expect(r.headers.get("cache-control")).toBe("no-store");
    expect(r.headers.get("vary")).toBe("Sec-Fetch-Dest");
    expect(r.headers.get("x-content-type-options")).toBe("nosniff");
    const css = await content(url.replace(/index\.html$/, "app.css"), "style");
    expect(css.status).toBe(200);
    expect(css.headers.get("content-type")).toContain("text/css");
  });

  it("returns the uniform 404 for top-level, tampered, cross-tenant, expired and revoked links", async () => {
    const a = await seed("tn_a", "alice");
    const b = await seed("tn_b", "carol");
    const ua = await signed(a);
    const ub = await signed(b);
    const nf = await (await content(`${CONTENT}/s/nope`)).text();
    const cases: Promise<Response>[] = [
      content(ua, "document"),
      content(ua, null),
      content(ua.replace(/index\.html$/, "app.css"), "iframe"),
      content(ua.replace(CONTENT, APP)),
      content(`${ua}?x=1`),
      content(ua.replace("/tn_a/", "/tn_b/")),
      content(ua.replace(a.pageId, b.pageId)),
      content(ua.replace(a.projectId, b.projectId)),
      content(ua.replace("/1/index.html", "/2/index.html")),
      content(ua.replace(/\.([0-9a-f]{64})\//, (_m, sig: string) => `.${sig.slice(0, 63)}${sig.endsWith("0") ? "1" : "0"}/`)),
      content(ua.replace(/\/s\/v1\.(\d+)\.(\d+)\./, (_m, e: string, x: string) => `/s/v1.${e}.${Number(x) + 1}.`)),
      content(ub.replace("/tn_b/", "/tn_a/").replace(b.pageId, a.pageId).replace(b.projectId, a.projectId)),
      content(ua.replace("index.html", "../index.html")),
      content(ua, "iframe", NOW + 4 * 3_600_000 + 1),
    ];
    for (const r of await Promise.all(cases)) {
      expect(r.status).toBe(404);
      expect(await r.text()).toBe(nf);
      expect(r.headers.get("vary")).toBe("Sec-Fetch-Dest");
    }
    // A grant change in A revokes A's outstanding links but not B's.
    expect((await app(`/api/t/tn_a/members`, { token: a.token, body: { account: "bob", role: "viewer" } })).status).toBe(200);
    expect((await content(ua)).status).toBe(404);
    expect((await content(ub)).status).toBe(200);
    expect((await content(await signed(a))).status).toBe(200);
  });
});

describe("live objects", () => {
  it("routes per (tenant, project), fences on grant change and survives hibernation", async () => {
    const a = await seed("tn_a", "alice");
    const b = await seed("tn_b", "carol");
    expect(liveObjectName("tn_a", a.projectId)).not.toBe(liveObjectName("tn_b", b.projectId));
    expect(liveObjectName("ab", "c")).not.toBe(liveObjectName("a", "bc"));
    const ra = await app(`/api/t/tn_a/p/site/live`, { token: a.token, headers: { upgrade: "websocket" } });
    const rb = await app(`/api/t/tn_b/p/site/live`, { token: b.token, headers: { upgrade: "websocket" } });
    expect(ra.headers.get("x-test-upgraded")).toBe("1");
    expect(rb.headers.get("x-test-upgraded")).toBe("1");
    const [sa, sb] = h.sockets;
    h.lives.hibernate();
    // A publish in A hints only A's socket, and the hint carries no content.
    await app(`/api/t/tn_a/p/site/pages/home/versions`, { token: a.token, body: { files: [{ path: "index.html", content: html("okapi") }] } });
    expect(sa?.received).toEqual([JSON.stringify({ type: "hint", seq: 2 })]);
    expect(sb?.received).toEqual([]);
    // Revocation fence: A's grant change closes A's socket only.
    await app(`/api/t/tn_a/members`, { token: a.token, body: { account: "bob", role: "viewer" } });
    expect(sa?.closed?.code).toBe(REVOKED_CLOSE);
    expect(sb?.closed).toBeNull();
    // A live object refuses a request routed under another tenant's name.
    const stub = euStub(h.env.LIVE_DO, liveObjectName("tn_a", a.projectId));
    const cross = await stub.fetch(new Request("https://live.internal/hint", { method: "POST", headers: { "x-lawh-internal-tenant": "tn_b", "x-lawh-internal-project": b.projectId }, body: JSON.stringify({ seq: 9 }) }));
    expect(cross.status).toBe(404);
  });
});

describe("body caps", () => {
  it("refuses oversized bodies by Content-Length and while streaming", async () => {
    const { readJson } = await import("../src/http.js");
    const big = JSON.stringify({ pad: "x".repeat(5000) });
    expect(await readJson(new Request(APP, { method: "POST", body: big, headers: { "content-length": String(big.length) } }), 1024)).toBeNull();
    const stream = new ReadableStream<Uint8Array>({
      pull(c) {
        c.enqueue(new TextEncoder().encode("x".repeat(512)));
      },
    });
    const req = new Request(APP, { method: "POST", body: stream, duplex: "half" } as RequestInit);
    expect(await readJson(req, 4096)).toBeNull();
    expect(await readJson(new Request(APP, { method: "POST", body: '{"a":1}' }), 1024)).toEqual({ a: 1 });
  });
});

describe("R2 path enforcement", () => {
  it("never leaves the tenant prefix", async () => {
    const bucket = new ScopedBucket(h.r2, "tn_a");
    const sha = "a".repeat(64);
    const good = blobKey("tn_a", sha, "01j00000000000000000000000");
    expect(isTenantBlobKey("tn_a", good)).toBe(true);
    for (const bad of [
      good.replace("tn_a", "tn_b"),
      `${good}/x`,
      `tenants/tn_a/blobs/${sha}/../../tn_b/blobs/${sha}/01j00000000000000000000000`,
      `tenants/tn_a/staging/${sha}/01j00000000000000000000000`,
      `tenants/tn_a/blobs/${sha.toUpperCase()}/01j00000000000000000000000`,
      "",
    ]) {
      expect(isTenantBlobKey("tn_a", bad)).toBe(false);
      await expect(bucket.get(bad)).rejects.toBeInstanceOf(R2PathError);
    }
    expect(() => blobKey("../x", sha, "01j00000000000000000000000")).toThrow(R2PathError);
    expect(() => new ScopedBucket(h.r2, "tn/a")).toThrow(R2PathError);
  });
});
