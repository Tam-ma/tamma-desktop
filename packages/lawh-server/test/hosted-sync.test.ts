/**
 * Hosted Lawh on Tamma's Cloudflare: Tamma account sign-in (Seat JWT + DPoP), workspace tenant
 * auto-provisioning and isolation, the Desktop publish/answer/comment API with idempotency,
 * the monotonic change feed, the browser handoff sign-in and the server-rendered web UI.
 */
import { beforeEach, describe, expect, it } from "vitest";

import { handleApp, safeNext } from "../src/app-worker.js";
import { handleContent } from "../src/content-worker.js";
import { accountForSeat, KEYS_STALE_MAX_MS, MAX_KEYS_BYTES, resetSeatKeyCache, seatKeys, tenantForWorkspace, verifySeat } from "../src/seat-auth.js";
import { SESSION_COOKIE } from "../src/session.js";
import { APP, CONTENT, harness, type Harness } from "./harness/runtime.js";
import { device, issuer, KEYS_URL, type Device, type Issuer } from "./harness/seat.js";

const NOW = 1_800_000_000_000;
let h: Harness;
let iss: Issuer;

beforeEach(async () => {
  resetSeatKeyCache();
  h = harness();
  Object.assign(h.env, { TAMMA_SEAT_KEYS_URL: KEYS_URL });
  iss = await issuer();
});

interface Seat {
  readonly dev: Device;
  readonly jwt: string;
  readonly tenant: string;
  readonly account: string;
  call(path: string, init?: { method?: string; body?: unknown; now?: number; headers?: Record<string, string>; jti?: string }): Promise<Response>;
}

async function seat(sub: string, tid: string): Promise<Seat> {
  const dev = await device();
  const jwt = await iss.mint({ sub, tid, jkt: dev.jkt, nowMs: NOW });
  return {
    dev,
    jwt,
    tenant: await tenantForWorkspace(tid),
    account: await accountForSeat(tid, sub),
    async call(path, init = {}) {
      const method = init.method ?? (init.body === undefined ? "GET" : "POST");
      const now = init.now ?? NOW;
      const u = new URL(APP + path);
      const dpop = await dev.proof({ method, path: u.pathname, bearer: jwt, nowMs: now, ...(init.jti ? { jti: init.jti } : {}) });
      return handleApp(
        new Request(APP + path, {
          method,
          headers: { authorization: `Bearer ${jwt}`, dpop, "x-tamma-device-key": dev.publicKey, ...(init.headers ?? {}) },
          ...(init.body === undefined ? {} : { body: JSON.stringify(init.body) }),
        }),
        h.env,
        { now, fetchKeys: iss.fetchKeys },
      );
    },
  };
}

const PAGE = { files: [{ path: "index.html", content: "<h1 id='plan'>Plan</h1>" }], decisions: [{ key: "acceptance", question: "Accept the plan?", context: "Gate for the build", options: [{ id: "accept", label: "Accept" }, { id: "reject", label: "Reject" }] }] };

async function web(path: string, cookie: string | null, init: { method?: string; form?: Record<string, string>; origin?: string; site?: string } = {}) {
  const method = init.method ?? (init.form ? "POST" : "GET");
  const headers: Record<string, string> = {};
  if (cookie) headers["cookie"] = `${SESSION_COOKIE}=${cookie}`;
  if (method !== "GET") {
    headers["origin"] = init.origin ?? APP;
    headers["sec-fetch-site"] = init.site ?? "same-origin";
  }
  if (init.form) headers["content-type"] = "application/x-www-form-urlencoded";
  return handleApp(new Request(APP + path, { method, headers, redirect: "manual", ...(init.form ? { body: new URLSearchParams(init.form).toString() } : {}) }), h.env, { now: NOW + 1000 });
}

async function signInBrowser(s: Seat, next: string): Promise<string> {
  const r = await s.call(`/api/t/${s.tenant}/handoff`, { body: { next } });
  expect(r.status).toBe(200);
  const { url } = (await r.json()) as { url: string };
  expect(url.startsWith(`${APP}/auth/handoff?code=${s.tenant}.`)).toBe(true);
  const res = await web(new URL(url).pathname + new URL(url).search, null);
  expect(res.status).toBe(303);
  expect(res.headers.get("location")).toBe(next);
  const cookie = res.headers.get("set-cookie") ?? "";
  expect(cookie).toContain("HttpOnly");
  expect(cookie).toContain("Secure");
  expect(cookie).toContain("SameSite=Lax");
  expect(cookie.startsWith(`${SESSION_COOKIE}=`)).toBe(true);
  // The code is single-use.
  expect((await web(new URL(url).pathname + new URL(url).search, null)).status).toBe(401);
  return cookie.slice(SESSION_COOKIE.length + 1).split(";")[0] ?? "";
}

describe("Tamma account sign-in", () => {
  it("verifies the seat, auto-provisions the workspace tenant once and joins later seats", async () => {
    const owner = await seat("seat_owner", "Tenant_ACME");
    const me = await owner.call("/api/me");
    expect(me.status).toBe(200);
    const body = (await me.json()) as Record<string, unknown>;
    expect(body).toEqual({ tenantId: owner.tenant, account: owner.account, role: "owner", appOrigin: APP, contentOrigin: CONTENT });
    expect(owner.tenant).toMatch(/^w-[0-9a-f]{40}$/);
    const teammate = await seat("seat_two", "Tenant_ACME");
    expect(((await (await teammate.call("/api/me")).json()) as { role: string }).role).toBe("manager");
    expect(((await (await owner.call("/api/me")).json()) as { role: string }).role).toBe("owner");
    expect(iss.fetches).toBe(1); // key set cached per isolate
  });

  it("rejects a missing, replayed, mis-bound or stale DPoP proof and a tampered seat", async () => {
    const s = await seat("seat_a", "tid_a");
    expect((await s.call("/api/me")).status).toBe(200);
    // Replayed proof id.
    expect((await s.call("/api/me", { jti: "replayjti0001" })).status).toBe(200);
    expect((await s.call("/api/me", { jti: "replayjti0001" })).status).toBe(401);
    // Stale proof (outside ±2 min) and expired seat.
    expect((await s.call("/api/me", { now: NOW + 16 * 60_000 })).status).toBe(401);
    const noProof = await handleApp(new Request(APP + "/api/me", { headers: { authorization: `Bearer ${s.jwt}` } }), h.env, { now: NOW, fetchKeys: iss.fetchKeys });
    expect(noProof.status).toBe(401);
    // A proof from another device than the seat's `cnf.jkt`.
    const other = await device();
    const wrongKey = await handleApp(
      new Request(APP + "/api/me", { headers: { authorization: `Bearer ${s.jwt}`, dpop: await other.proof({ method: "GET", path: "/api/me", bearer: s.jwt, nowMs: NOW }), "x-tamma-device-key": other.publicKey } }),
      h.env,
      { now: NOW, fetchKeys: iss.fetchKeys },
    );
    expect(wrongKey.status).toBe(401);
    // Proof bound to another path.
    const wrongPath = await handleApp(
      new Request(APP + "/api/me", { headers: { authorization: `Bearer ${s.jwt}`, dpop: await s.dev.proof({ method: "GET", path: "/api/other", bearer: s.jwt, nowMs: NOW }), "x-tamma-device-key": s.dev.publicKey } }),
      h.env,
      { now: NOW, fetchKeys: iss.fetchKeys },
    );
    expect(wrongPath.status).toBe(401);
    const [hd, , sig] = s.jwt.split(".");
    const forged = `${hd}.${Buffer.from(JSON.stringify({ iss: "tamma-desktop-id", aud: "tamma-brain", sub: "x", tid: "tid_a", exp: NOW / 1000 + 600, cnf: { jkt: s.dev.jkt } })).toString("base64url")}.${sig}`;
    expect(await verifySeat({ method: "GET", path: "/api/me", bearer: forged, dpop: null, deviceKey: null }, iss.keySet, NOW)).toBeNull();
  });

  it("fails closed when no seat key URL is configured or the issuer is wrong", async () => {
    const s = await seat("seat_a", "tid_a");
    Object.assign(h.env, { TAMMA_SEAT_KEYS_URL: "" });
    expect((await s.call("/api/me")).status).toBe(401);
    Object.assign(h.env, { TAMMA_SEAT_KEYS_URL: KEYS_URL });
    const dev = await device();
    const wrongIss = await iss.mint({ sub: "seat_a", tid: "tid_a", jkt: dev.jkt, nowMs: NOW, iss: "someone-else" });
    const r = await handleApp(
      new Request(APP + "/api/me", { headers: { authorization: `Bearer ${wrongIss}`, dpop: await dev.proof({ method: "GET", path: "/api/me", bearer: wrongIss, nowMs: NOW }), "x-tamma-device-key": dev.publicKey } }),
      h.env,
      { now: NOW, fetchKeys: iss.fetchKeys },
    );
    expect(r.status).toBe(401);
  });

  it("keeps a removed teammate out instead of silently rejoining them", async () => {
    const owner = await seat("seat_owner", "tid_team");
    const mate = await seat("seat_mate", "tid_team");
    await owner.call("/api/me");
    await mate.call("/api/me");
    expect((await owner.call(`/api/t/${owner.tenant}/members`, { body: { account: mate.account, role: null } })).status).toBe(200);
    expect((await mate.call("/api/me")).status).toBe(404);
  });
});

describe("workspace isolation", () => {
  it("never lets one workspace's seat read, answer or sync another workspace", async () => {
    const a = await seat("seat_a", "tid_a");
    const b = await seat("seat_b", "tid_b");
    expect((await a.call(`/api/t/${a.tenant}/p/site/pages/home/versions`, { body: PAGE })).status).toBe(200);
    await b.call("/api/me");
    for (const path of [`/api/t/${a.tenant}/p/site/pages/home`, `/api/t/${a.tenant}/events`, `/api/t/${a.tenant}/p/site/pages/home/content-url`]) {
      const r = await b.call(path, path.endsWith("content-url") ? { body: {} } : {});
      expect(r.status).toBe(404);
      expect(await r.json()).toEqual({ error: "NOT_FOUND" });
    }
    expect((await b.call(`/api/t/${a.tenant}/p/site/pages/home/answers`, { body: { decisionKey: "acceptance", optionId: "accept", expectedSeq: 0 } })).status).toBe(404);
    expect((await b.call(`/api/t/${a.tenant}/handoff`, { body: {} })).status).toBe(404);
    // The browser session of B cannot open A's pages either.
    const cookieB = await signInBrowser(b, `/t/${b.tenant}/inbox`);
    expect((await web(`/t/${a.tenant}/p/site/pages/home`, cookieB)).status).toBe(404);
  });
});

describe("Desktop sync API", () => {
  it("publishes idempotently, answers with CAS + idempotency and feeds monotonic events", async () => {
    const s = await seat("seat_a", "tid_a");
    const base = `/api/t/${s.tenant}/p/site/pages/plan`;
    const first = await s.call(`${base}/versions`, { body: { ...PAGE, idempotencyKey: "pub:pg_1:v1" } });
    expect(first.status).toBe(200);
    const published = (await first.json()) as { version: number; seq: number };
    const objects = h.r2.objects.size;
    // A retry after a lost reply replays without uploading anything again.
    const retry = await s.call(`${base}/versions`, { body: { ...PAGE, idempotencyKey: "pub:pg_1:v1" } });
    expect(await retry.json()).toMatchObject({ version: published.version, replayed: true });
    expect(h.r2.objects.size).toBe(objects);
    // The same key with other content is refused.
    const reused = await s.call(`${base}/versions`, { body: { ...PAGE, files: [{ path: "index.html", content: "other" }], idempotencyKey: "pub:pg_1:v1" } });
    expect(reused.status).toBe(409);

    const answer = { decisionKey: "acceptance", optionId: "accept", expectedSeq: 0, notes: "Looks right", idempotencyKey: "desktop:an_1" };
    const a1 = await s.call(`${base}/answers`, { body: answer });
    expect(await a1.json()).toMatchObject({ settledOption: "accept", answerSeq: 1 });
    expect(await (await s.call(`${base}/answers`, { body: answer })).json()).toMatchObject({ answerSeq: 1, replayed: true });
    const stale = await s.call(`${base}/answers`, { body: { ...answer, optionId: "reject", idempotencyKey: "desktop:an_2" } });
    expect(stale.status).toBe(409);
    expect(await stale.json()).toEqual({ error: "CONFLICT", answerSeq: 1 });

    const c1 = await s.call(`${base}/comments`, { body: { body: "From Desktop", clientId: "desktop:cm_1" } });
    const c2 = await s.call(`${base}/comments`, { body: { body: "From Desktop", clientId: "desktop:cm_1" } });
    expect(((await c2.json()) as { commentId: string }).commentId).toBe(((await c1.json()) as { commentId: string }).commentId);

    const feed = (await (await s.call(`/api/t/${s.tenant}/events?after=0`)).json()) as { events: { seq: number; kind: string }[]; next: number; more: boolean; head: number };
    expect(feed.events.map((e) => e.kind)).toEqual(["version", "answer", "comment"]);
    const seqs = feed.events.map((e) => e.seq);
    expect([...seqs].sort((x, y) => x - y)).toEqual(seqs);
    expect(feed.next).toBe(feed.head);
    expect(feed.events[1]).toMatchObject({ project: "site", page: "plan", decisionKey: "acceptance", optionId: "accept", answerSeq: 1, account: s.account, notes: "Looks right", idempotencyKey: "desktop:an_1" });
    // Paging by cursor never skips or repeats.
    const p1 = (await (await s.call(`/api/t/${s.tenant}/events?after=0&limit=1`)).json()) as { events: { seq: number }[]; next: number; more: boolean };
    const p2 = (await (await s.call(`/api/t/${s.tenant}/events?after=${p1.next}&limit=5`)).json()) as { events: { seq: number }[]; more: boolean };
    expect([...p1.events, ...p2.events].map((e) => e.seq)).toEqual(seqs);
    expect(p1.more).toBe(true);
    expect(p2.more).toBe(false);
    // A live hint reached the tenant feed object for each change.
    h.lives.instance(`${s.tenant.length}:${s.tenant}|5:_feed`);
  });

  it("refuses a credential-shaped page before it is stored", async () => {
    const s = await seat("seat_a", "tid_a");
    const syntheticKey = ["sk", "ant", ""].join("-") + "A".repeat(24);
    const r = await s.call(`/api/t/${s.tenant}/p/site/pages/leak/versions`, { body: { files: [{ path: "index.html", content: syntheticKey }] } });
    expect(r.status).toBe(422);
    expect(await r.json()).toEqual({ error: "UNPROCESSABLE", reason: "LAWH.SECRET.ANTHROPIC" });
    expect(h.r2.objects.size).toBe(0);
  });

  it("refuses a Desktop write that carries a foreign browser Origin", async () => {
    const s = await seat("seat_a", "tid_a");
    const r = await s.call(`/api/t/${s.tenant}/p/site/pages/plan/versions`, { body: PAGE, headers: { origin: "https://evil.example" } });
    expect(r.status).toBe(403);
  });
});

describe("web UI", () => {
  it("renders the page in a sandboxed content frame under a strict CSP and accepts web answers and comments", async () => {
    const s = await seat("seat_a", "tid_a");
    const base = `/api/t/${s.tenant}/p/site/pages/plan`;
    await s.call(`${base}/versions`, { body: { ...PAGE, decisions: [{ ...PAGE.decisions[0], question: "Accept <b>the</b> plan?" }] } });
    const pagePath = `/t/${s.tenant}/p/site/pages/plan`;
    expect((await web(pagePath, null)).status).toBe(401);
    const cookie = await signInBrowser(s, pagePath);

    const page = await web(pagePath, cookie);
    expect(page.status).toBe(200);
    const csp = page.headers.get("content-security-policy") ?? "";
    for (const part of ["default-src 'none'", "script-src 'none'", `frame-src ${CONTENT}`, "form-action 'self'", "frame-ancestors 'none'"]) expect(csp).toContain(part);
    expect(page.headers.get("x-frame-options")).toBe("DENY");
    const html = await page.text();
    expect(html).toContain('sandbox="allow-scripts"');
    expect(html).not.toContain("allow-same-origin");
    expect(html).toContain("Accept &lt;b&gt;the&lt;/b&gt; plan?");
    expect(html).not.toContain("<script");
    const src = /<iframe[^>]+src="([^"]+)"/.exec(html)?.[1]?.replace(/&amp;/g, "&") ?? "";
    expect(src.startsWith(`${CONTENT}/s/`)).toBe(true);
    const framed = await handleContent(new Request(src, { headers: { "sec-fetch-dest": "iframe" } }), h.env, { now: NOW + 1000 });
    expect(await framed.text()).toContain("Plan");
    expect(framed.headers.get("content-security-policy")).toContain(`frame-ancestors ${APP} tauri://localhost`);

    const csrf = /name="csrf" value="([0-9a-f]+)"/.exec(html)?.[1] ?? "";
    const decisionId = /name="decisionId" value="([^"]+)"/.exec(html)?.[1] ?? "";
    // Missing CSRF / foreign origin are refused.
    expect((await web(`${pagePath}/answer`, cookie, { form: { decisionId, optionId: "accept", expectedSeq: "0" } })).status).toBe(403);
    expect((await web(`${pagePath}/answer`, cookie, { form: { csrf, decisionId, optionId: "accept", expectedSeq: "0" }, origin: CONTENT, site: "cross-site" })).status).toBe(403);
    const answered = await web(`${pagePath}/answer`, cookie, { form: { csrf, decisionId, optionId: "reject", expectedSeq: "0", notes: "Needs work" } });
    expect(answered.status).toBe(303);
    expect(answered.headers.get("location")).toBe(`${pagePath}?m=answered`);
    const conflict = await web(`${pagePath}/answer`, cookie, { form: { csrf, decisionId, optionId: "accept", expectedSeq: "0" } });
    expect(conflict.headers.get("location")).toBe(`${pagePath}?m=conflict`);
    const comment = await web(`${pagePath}/comment`, cookie, { form: { csrf, body: "<img src=x onerror=alert(1)>" } });
    expect(comment.headers.get("location")).toBe(`${pagePath}?m=commented`);
    const after = await (await web(`${pagePath}?m=answered`, cookie)).text();
    expect(after).toContain("&lt;img src=x onerror=alert(1)&gt;");
    expect(after).toContain("Answered: Reject");

    // Desktop receives the web answer and comment through the feed.
    const feed = (await (await s.call(`/api/t/${s.tenant}/events?after=0`)).json()) as { events: Record<string, unknown>[] };
    expect(feed.events.filter((e) => e["kind"] === "answer")).toEqual([
      expect.objectContaining({ decisionKey: "acceptance", optionId: "reject", answerSeq: 1, surface: "web", notes: "Needs work", account: s.account }),
    ]);
    expect(feed.events.some((e) => e["kind"] === "comment" && e["body"] === "<img src=x onerror=alert(1)>")).toBe(true);

    const inbox = await web(`/t/${s.tenant}/inbox`, cookie);
    expect(await inbox.text()).toContain(`href="/t/${s.tenant}/p/site/pages/plan"`);
    expect((await web("/", cookie)).headers.get("location")).toBe(`/t/${s.tenant}/inbox`);
    const out = await web("/auth/sign-out", cookie, { method: "POST" });
    expect(out.headers.get("set-cookie")).toContain("Max-Age=0");
  });

  it("only redirects a handoff to the same tenant's pages", async () => {
    const s = await seat("seat_a", "tid_a");
    const r = await s.call(`/api/t/${s.tenant}/handoff`, { body: { next: "https://evil.example/" } });
    const { url } = (await r.json()) as { url: string };
    const res = await web(new URL(url).pathname + new URL(url).search, null);
    expect(res.headers.get("location")).toBe(`/t/${s.tenant}/inbox`);
    expect((await web("/auth/handoff?code=bogus", null)).status).toBe(401);
  });
});

/** A credential-shaped string assembled at run time (never a literal token in the source). */
const syntheticKey = (): string => ["gh", "p_"].join("") + "Z9".repeat(14);

describe("secret scanner on every person-written field", () => {
  it("refuses decision wording, answer notes and comment bodies that carry a credential (API)", async () => {
    const s = await seat("seat_a", "tid_a");
    const base = `/api/t/${s.tenant}/p/site/pages/plan`;
    const leaky = [
      { ...PAGE.decisions[0], question: `Rotate ${syntheticKey()}?` },
      { ...PAGE.decisions[0], context: `token ${syntheticKey()}` },
      { ...PAGE.decisions[0], options: [{ id: "accept", label: "Accept", detail: syntheticKey() }, { id: "reject", label: "Reject" }] },
    ];
    for (const d of leaky) {
      const r = await s.call(`${base}/versions`, { body: { ...PAGE, decisions: [d] } });
      expect(r.status).toBe(422);
      expect(await r.json()).toEqual({ error: "UNPROCESSABLE", reason: "LAWH.SECRET.GITHUB" });
    }
    expect(h.r2.objects.size).toBe(0);

    expect((await s.call(`${base}/versions`, { body: PAGE })).status).toBe(200);
    const notes = await s.call(`${base}/answers`, { body: { decisionKey: "acceptance", optionId: "accept", expectedSeq: 0, notes: `use ${syntheticKey()}` } });
    expect(notes.status).toBe(422);
    expect(await notes.json()).toEqual({ error: "UNPROCESSABLE", reason: "LAWH.SECRET.GITHUB" });
    const comment = await s.call(`${base}/comments`, { body: { body: `here: ${syntheticKey()}` } });
    expect(comment.status).toBe(422);
    expect(await comment.json()).toEqual({ error: "UNPROCESSABLE", reason: "LAWH.SECRET.GITHUB" });
    // Nothing of it reached the feed.
    const feed = (await (await s.call(`/api/t/${s.tenant}/events?after=0`)).json()) as { events: { kind: string }[] };
    expect(feed.events.map((e) => e.kind)).toEqual(["version"]);
    expect(JSON.stringify(feed)).not.toContain(["gh", "p_"].join(""));
  });

  it("refuses them from the web forms too, with a plain notice", async () => {
    const s = await seat("seat_a", "tid_a");
    await s.call(`/api/t/${s.tenant}/p/site/pages/plan/versions`, { body: PAGE });
    const pagePath = `/t/${s.tenant}/p/site/pages/plan`;
    const cookie = await signInBrowser(s, pagePath);
    const html = await (await web(pagePath, cookie)).text();
    const csrf = /name="csrf" value="([0-9a-f]+)"/.exec(html)?.[1] ?? "";
    const decisionId = /name="decisionId" value="([^"]+)"/.exec(html)?.[1] ?? "";
    const a = await web(`${pagePath}/answer`, cookie, { form: { csrf, decisionId, optionId: "accept", expectedSeq: "0", notes: syntheticKey() } });
    expect(a.headers.get("location")).toBe(`${pagePath}?m=secret`);
    const c = await web(`${pagePath}/comment`, cookie, { form: { csrf, body: syntheticKey() } });
    expect(c.headers.get("location")).toBe(`${pagePath}?m=secret`);
    const shown = await (await web(`${pagePath}?m=secret`, cookie)).text();
    expect(shown).toContain("looks like it contains a secret");
    expect(shown).not.toContain(["gh", "p_"].join(""));
  });
});

describe("seat key set fetch", () => {
  const T0 = 1_800_000_000_000;

  it("follows no redirect, sets a deadline and fails closed on redirects", async () => {
    expect(await seatKeys(KEYS_URL, T0, iss.fetchKeys)).not.toBeNull();
    expect(iss.lastInit?.redirect).toBe("manual");
    expect(iss.lastInit?.signal).toBeInstanceOf(AbortSignal);
    resetSeatKeyCache();
    iss.mode = "redirect";
    expect(await seatKeys(KEYS_URL, T0, iss.fetchKeys)).toBeNull();
  });

  it("refuses a key set over the byte cap, declared or streamed, and one without an issuer", async () => {
    for (const mode of ["huge", "huge-streamed", "no-issuer"] as const) {
      resetSeatKeyCache();
      iss.mode = mode;
      expect(await seatKeys(KEYS_URL, T0, iss.fetchKeys), mode).toBeNull();
    }
    expect(MAX_KEYS_BYTES).toBeLessThanOrEqual(64 * 1024);
  });

  it("uses earlier keys while the issuer is down for a bounded time, then fails closed", async () => {
    const fresh = await seatKeys(KEYS_URL, T0, iss.fetchKeys);
    expect(fresh).not.toBeNull();
    for (const mode of ["down", "throws", "redirect", "huge"] as const) {
      iss.mode = mode;
      expect(await seatKeys(KEYS_URL, T0 + 10 * 60 * 1000, iss.fetchKeys), mode).toEqual(fresh);
    }
    iss.mode = "down";
    expect(await seatKeys(KEYS_URL, T0 + KEYS_STALE_MAX_MS + 1, iss.fetchKeys)).toBeNull();
    // Back up: keys are fetched again and seats work.
    iss.mode = "ok";
    expect(await seatKeys(KEYS_URL, T0 + KEYS_STALE_MAX_MS + 2, iss.fetchKeys)).not.toBeNull();
  });
});

describe("app worker hardening", () => {
  it("accepts page actions only as POST", async () => {
    const s = await seat("seat_a", "tid_a");
    const base = `/api/t/${s.tenant}/p/site/pages/plan`;
    expect((await s.call(`${base}/versions`, { body: PAGE })).status).toBe(200);
    for (const action of ["versions", "answers", "comments", "content-url"]) {
      for (const method of ["GET", "PUT", "DELETE"]) {
        expect((await s.call(`${base}/${action}`, { method })).status, `${method} ${action}`).toBe(405);
      }
    }
    const content = await s.call(`${base}/content-url`, { body: {} });
    expect(content.status).toBe(200);
    expect(((await content.json()) as { url: string }).url.startsWith(`${CONTENT}/s/`)).toBe(true);
  });

  it("never hands a browser off to a form-action path", () => {
    const t = "w-0123456789abcdef0123456789abcdef01234567";
    expect(safeNext(t, `/t/${t}/inbox`)).toBe(`/t/${t}/inbox`);
    expect(safeNext(t, `/t/${t}/p/site/pages/plan`)).toBe(`/t/${t}/p/site/pages/plan`);
    expect(safeNext(t, `/t/${t}/p/site/pages/plan/answer`)).toBeNull();
    expect(safeNext(t, `/t/${t}/p/site/pages/plan/comment`)).toBeNull();
    expect(safeNext(t, `/t/other/p/site/pages/plan`)).toBeNull();
    expect(safeNext(t, "https://evil.example/")).toBeNull();
  });

  it("refuses a CSRF token that differs only slightly, and marks only flagged options as recommended", async () => {
    const s = await seat("seat_a", "tid_a");
    const decisions = [
      { key: "acceptance", question: "Ship?", options: [{ id: "accept", label: "Accept" }, { id: "reject", label: "Reject", recommended: true }] },
      { key: "plain", question: "Colour?", options: [{ id: "red", label: "Red" }, { id: "blue", label: "Blue" }] },
    ];
    await s.call(`/api/t/${s.tenant}/p/site/pages/plan/versions`, { body: { ...PAGE, decisions } });
    const pagePath = `/t/${s.tenant}/p/site/pages/plan`;
    const cookie = await signInBrowser(s, pagePath);
    const html = await (await web(pagePath, cookie)).text();
    const labels = [...html.matchAll(/<label class="option( recommended)?"><input type="radio" name="optionId" value="([a-z]+)"/g)].map((m) => [m[2], m[1] !== undefined]);
    expect(labels).toEqual([["accept", false], ["reject", true], ["red", false], ["blue", false]]);

    const csrf = /name="csrf" value="([0-9a-f]+)"/.exec(html)?.[1] ?? "";
    const decisionId = /name="decisionId" value="([^"]+)"/.exec(html)?.[1] ?? "";
    const flipped = csrf.slice(0, -1) + (csrf.endsWith("0") ? "1" : "0");
    for (const bad of [flipped, csrf.slice(0, -1), `${csrf}0`, ""]) {
      expect((await web(`${pagePath}/answer`, cookie, { form: { csrf: bad, decisionId, optionId: "accept", expectedSeq: "0" } })).status).toBe(403);
    }
    expect((await web(`${pagePath}/answer`, cookie, { form: { csrf, decisionId, optionId: "accept", expectedSeq: "0" } })).status).toBe(303);
  });
});
