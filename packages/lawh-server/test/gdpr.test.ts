/**
 * Data protection of hosted Lawh: EU jurisdiction for every Durable Object, export of all
 * workspace data, hard deletion (workspace, account, erasure hook) of rows and R2 blobs with
 * a content-free audit trail, the 12-month (365-day) retention purge, and zero reads without
 * sign-in.
 */
import { beforeEach, describe, expect, it } from "vitest";

import { EXPORT_MAX_FILE_BYTES, handleApp } from "../src/app-worker.js";
import { handleContent } from "../src/content-worker.js";
import { resetSeatKeyCache, accountForSeat, tenantForWorkspace } from "../src/seat-auth.js";
import { RETENTION_MS, TenantDO } from "../src/tenant-do.js";
import { APP, CONTENT, FakeNamespace, harness, type Harness } from "./harness/runtime.js";
import { device, issuer, KEYS_URL, type Issuer } from "./harness/seat.js";

const NOW = 1_800_000_000_000;
const DAY = 24 * 60 * 60 * 1000;
let h: Harness;
let iss: Issuer;
/** The tenant objects' clock (the Worker clock stays at NOW so seats stay valid). */
let doNow = NOW;

beforeEach(async () => {
  resetSeatKeyCache();
  h = harness();
  doNow = NOW;
  const clocked = new FakeNamespace((s) => new TenantDO(s, h.env, { now: () => doNow }));
  Object.assign(h.env, { TAMMA_SEAT_KEYS_URL: KEYS_URL, TENANT_DO: clocked });
  Object.assign(h, { tenants: clocked });
  iss = await issuer();
});

interface Seat {
  readonly tenant: string;
  readonly account: string;
  call(path: string, init?: { method?: string; body?: unknown }): Promise<Response>;
}

async function seat(sub: string, tid: string): Promise<Seat> {
  const dev = await device();
  const jwt = await iss.mint({ sub, tid, jkt: dev.jkt, nowMs: NOW });
  return {
    tenant: await tenantForWorkspace(tid),
    account: await accountForSeat(tid, sub),
    async call(path, init = {}) {
      const method = init.method ?? (init.body === undefined ? "GET" : "POST");
      const dpop = await dev.proof({ method, path: new URL(APP + path).pathname, bearer: jwt, nowMs: NOW });
      return handleApp(
        new Request(APP + path, {
          method,
          headers: { authorization: `Bearer ${jwt}`, dpop, "x-tamma-device-key": dev.publicKey },
          ...(init.body === undefined ? {} : { body: JSON.stringify(init.body) }),
        }),
        h.env,
        { now: NOW, fetchKeys: iss.fetchKeys },
      );
    },
  };
}

const HTML = "<h1 id='plan'>Plan for the build</h1>";
const PAGE = {
  files: [{ path: "index.html", content: HTML }],
  decisions: [{ key: "acceptance", question: "Accept the plan?", context: "Gate", options: [{ id: "accept", label: "Accept" }, { id: "reject", label: "Reject" }] }],
};

async function publish(s: Seat, page = "home", body: unknown = PAGE): Promise<void> {
  expect((await s.call(`/api/t/${s.tenant}/p/site/pages/${page}/versions`, { body })).status).toBe(200);
}

function rows(tenant: string, table: string): number {
  const db = h.tenants.states.get(tenant)!.sql.db;
  return Number((db.prepare(`SELECT COUNT(*) AS n FROM ${table}`).get() as { n: number | bigint }).n);
}

function auditRows(tenant: string): { action: string; via: string; counts: string }[] {
  return h.tenants.states.get(tenant)!.sql.db.prepare(`SELECT action, via, counts FROM audit ORDER BY seq`).all() as never;
}

function blobs(tenant: string): string[] {
  return [...h.r2.objects.keys()].filter((k) => k.startsWith(`tenants/${tenant}/`));
}

const CONTENT_TABLES = ["pages", "versions", "files", "decisions", "answers", "comments", "events", "receipts", "handoffs", "members", "projects"];

describe("EU jurisdiction", () => {
  it("addresses every tenant and live object through the EU jurisdiction only", async () => {
    const a = await seat("alice", "ws-eu");
    await publish(a);
    const url = (await (await a.call(`/api/t/${a.tenant}/p/site/pages/home/content-url`, { body: {} })).json()) as { url: string };
    expect((await handleContent(new Request(url.url, { headers: { "sec-fetch-dest": "iframe" } }), h.env, { now: NOW })).status).toBe(200);
    const tenants = (h.env.TENANT_DO as FakeNamespace<TenantDO>).jurisdictions;
    expect(tenants.length).toBeGreaterThan(2);
    expect(new Set(tenants)).toEqual(new Set(["eu"]));
    expect(new Set(h.lives.jurisdictions)).toEqual(new Set(["eu"]));
    // The harness refuses any object addressed outside the EU jurisdiction.
    expect(() => h.env.TENANT_DO.get(h.env.TENANT_DO.idFromName(a.tenant))).toThrow(/EU jurisdiction/);
  });
});

describe("export", () => {
  it("returns every page, version file, decision, answer, comment and member of the workspace", async () => {
    const a = await seat("alice", "ws-x");
    const b = await seat("bob", "ws-x");
    await publish(a);
    await publish(a, "home", { ...PAGE, files: [{ path: "index.html", content: HTML + "<p>v2</p>" }] });
    expect((await b.call(`/api/t/${b.tenant}/p/site/pages/home/answers`, { body: { decisionKey: "acceptance", optionId: "accept", expectedSeq: 0, notes: "ship it", idempotencyKey: "desktop-ans-1" } })).status).toBe(200);
    expect((await b.call(`/api/t/${b.tenant}/p/site/pages/home/comments`, { body: { body: "Looks right" } })).status).toBe(200);

    const r = await a.call(`/api/t/${a.tenant}/export`);
    expect(r.status).toBe(200);
    expect(r.headers.get("content-disposition")).toContain("attachment");
    const text = await r.text();
    expect(text).not.toContain("r2Key");
    expect(text).not.toContain(`tenants/${a.tenant}/blobs`);
    const out = JSON.parse(text) as {
      format: string; retentionDays: number; members: { account: string }[];
      pages: { page: string; versions: { version: number; files: { path: string; contentBase64?: string }[] }[]; decisions: { key: string; answers: { account: string; notes: string }[] }[]; comments: { body: string; account: string }[] }[];
      events: { kind: string; account?: string; notes?: string; body?: string }[]; receipts: { account: string; op: string; key: string; response: { answerSeq?: number } }[]; audit: { action: string }[];
    };
    expect(out.format).toBe("tamma-lawh-export/v1");
    expect(out.retentionDays).toBe(365);
    expect(out.members.map((m) => m.account).sort()).toEqual([a.account, b.account].sort());
    const page = out.pages[0]!;
    expect(page.versions.map((v) => v.version)).toEqual([1, 2]);
    const decode = (s?: string) => new TextDecoder().decode(Uint8Array.from(atob(s ?? ""), (c) => c.charCodeAt(0)));
    expect(decode(page.versions[0]!.files[0]!.contentBase64)).toBe(HTML);
    expect(decode(page.versions[1]!.files[0]!.contentBase64)).toContain("v2");
    expect(page.decisions[0]!.answers).toEqual([expect.objectContaining({ account: b.account, notes: "ship it" })]);
    expect(page.comments).toEqual([expect.objectContaining({ account: b.account, body: "Looks right" })]);
    // The activity feed (with who did what) and the idempotency receipts are exported too.
    expect(out.events.map((e) => e.kind)).toEqual(["version", "version", "answer", "comment"]);
    expect(out.events[2]).toMatchObject({ account: b.account, notes: "ship it" });
    expect(out.events[3]).toMatchObject({ account: b.account, body: "Looks right" });
    expect(out.receipts).toEqual([expect.objectContaining({ account: b.account, op: "answer", key: "desktop-ans-1", response: expect.objectContaining({ answerSeq: 1 }) })]);
    expect(out.audit.map((x) => x.action)).toEqual(["export"]);
    expect(EXPORT_MAX_FILE_BYTES).toBeGreaterThan(0);
  });

  it("is refused without sign-in and across workspaces", async () => {
    const a = await seat("alice", "ws-x");
    const other = await seat("eve", "ws-other");
    await publish(a);
    expect((await handleApp(new Request(`${APP}/api/t/${a.tenant}/export`), h.env, { now: NOW })).status).toBe(401);
    expect((await other.call(`/api/t/${a.tenant}/export`)).status).toBe(404);
  });
});

describe("hard delete", () => {
  it("deletes every SQLite row and R2 blob of the workspace, keeps only a content-free audit row", async () => {
    const a = await seat("alice", "ws-del");
    await publish(a);
    await a.call(`/api/t/${a.tenant}/p/site/pages/home/answers`, { body: { decisionKey: "acceptance", optionId: "accept", expectedSeq: 0, notes: "private note" } });
    await a.call(`/api/t/${a.tenant}/p/site/pages/home/comments`, { body: { body: "private comment" } });
    const signed = (await (await a.call(`/api/t/${a.tenant}/p/site/pages/home/content-url`, { body: {} })).json()) as { url: string };
    // A staged blob nobody committed is under the prefix too: the erasure sweeps it.
    h.r2.objects.set(`tenants/${a.tenant}/blobs/${"0".repeat(64)}/01jabcdefghjkmnpqrstvwxyz0`, new Uint8Array([1]));
    expect(blobs(a.tenant).length).toBe(2);

    const r = await a.call(`/api/t/${a.tenant}`, { method: "DELETE" });
    expect(r.status).toBe(200);
    expect(await r.json()).toMatchObject({ erased: true, blobsDeleted: 2, blobsPending: 0 });

    for (const t of CONTENT_TABLES) expect(rows(a.tenant, t), t).toBe(0);
    expect(blobs(a.tenant)).toEqual([]);
    const audit = auditRows(a.tenant);
    expect(audit.map((x) => x.action)).toEqual(["erase_workspace"]);
    const auditText = JSON.stringify(audit);
    for (const leaked of [a.account, "private", "Plan", "acceptance"]) expect(auditText).not.toContain(leaked);

    // Later reads find nothing; the old signed link is dead.
    expect((await a.call(`/api/t/${a.tenant}/p/site/pages/home`)).status).toBe(404);
    const feed = (await (await a.call(`/api/t/${a.tenant}/events`)).json()) as { events: unknown[] };
    expect(feed.events).toEqual([]);
    expect((await handleContent(new Request(signed.url, { headers: { "sec-fetch-dest": "iframe" } }), h.env, { now: NOW })).status).toBe(404);
  });

  it("is for the owner or an admin; a member deletes only their own data", async () => {
    const a = await seat("alice", "ws-two");
    const b = await seat("bob", "ws-two");
    await publish(a);
    await a.call(`/api/t/${a.tenant}/p/site/pages/home/answers`, { body: { decisionKey: "acceptance", optionId: "reject", expectedSeq: 0 } });
    await b.call(`/api/t/${b.tenant}/p/site/pages/home/answers`, { body: { decisionKey: "acceptance", optionId: "accept", expectedSeq: 1, notes: "bob's note" } });
    await b.call(`/api/t/${b.tenant}/p/site/pages/home/comments`, { body: { body: "bob's comment" } });
    expect((await b.call(`/api/t/${b.tenant}`, { method: "DELETE" })).status).toBe(404);

    const r = await b.call(`/api/t/${b.tenant}/account`, { method: "DELETE" });
    expect(r.status).toBe(200);
    expect(await r.json()).toMatchObject({ erased: true, counts: { answers: 1, comments: 1 } });
    const db = h.tenants.states.get(a.tenant)!.sql.db;
    for (const t of ["answers", "comments", "members", "events", "receipts"]) {
      const n = (db.prepare(`SELECT COUNT(*) AS n FROM ${t} WHERE ${t === "events" ? "json_extract(data, '$.account')" : "account"} = ?`).get(b.account) as { n: number }).n;
      expect(Number(n), t).toBe(0);
    }
    // Alice's page and answer stay; the decision falls back to her answer.
    const page = (await (await a.call(`/api/t/${a.tenant}/p/site/pages/home`)).json()) as { decisions: { settledOption: string }[] };
    expect(page.decisions[0]!.settledOption).toBe("reject");
    expect(blobs(a.tenant).length).toBe(1);
    expect(auditRows(a.tenant).map((x) => x.action)).toEqual(["erase_account"]);
  });

  it("the last member deleting their account erases the whole workspace", async () => {
    const a = await seat("alice", "ws-solo");
    await publish(a);
    expect((await a.call(`/api/t/${a.tenant}/account`, { method: "DELETE" })).status).toBe(200);
    for (const t of CONTENT_TABLES) expect(rows(a.tenant, t), t).toBe(0);
    expect(blobs(a.tenant)).toEqual([]);
  });

  it("retries a failed blob delete from the alarm until the blob is gone", async () => {
    const a = await seat("alice", "ws-retry");
    await publish(a);
    const [key] = blobs(a.tenant);
    h.r2.failDeletes.add(key!);
    const out = (await (await a.call(`/api/t/${a.tenant}`, { method: "DELETE" })).json()) as { blobsPending: number };
    expect(out.blobsPending).toBe(1);
    expect(blobs(a.tenant)).toEqual([key]);
    const state = h.tenants.states.get(a.tenant)!;
    expect(state.alarm).not.toBeNull();
    doNow = state.alarm!;
    await h.tenants.instance(a.tenant).alarm();
    expect(blobs(a.tenant)).toEqual([]);
    expect(rows(a.tenant, "pending_blob_deletes")).toBe(0);
  });

  it("the account-erasure hook needs its token and erases a workspace or one account", async () => {
    const a = await seat("alice", "ws-hook");
    const b = await seat("bob", "ws-hook");
    await publish(a);
    await b.call(`/api/t/${b.tenant}/p/site/pages/home/comments`, { body: { body: "hello" } });
    const hook = (body: unknown, token?: string) =>
      handleApp(new Request(`${APP}/internal/erase`, { method: "POST", headers: token ? { authorization: `Bearer ${token}` } : {}, body: JSON.stringify(body) }), h.env, { now: NOW });
    const token = "e".repeat(48);
    expect((await hook({ tenantId: a.tenant }, token)).status).toBe(404);
    Object.assign(h.env, { LAWH_ERASURE_TOKEN: token });
    expect((await hook({ tenantId: a.tenant })).status).toBe(404);
    expect((await hook({ tenantId: a.tenant }, "f".repeat(48))).status).toBe(404);
    expect((await hook({ tenantId: a.tenant, account: b.account }, token)).status).toBe(200);
    expect(rows(a.tenant, "comments")).toBe(0);
    expect(rows(a.tenant, "pages")).toBe(1);
    expect((await hook({ tenantId: a.tenant }, token)).status).toBe(200);
    for (const t of CONTENT_TABLES) expect(rows(a.tenant, t), t).toBe(0);
    expect(blobs(a.tenant)).toEqual([]);
    expect(auditRows(a.tenant).map((x) => [x.action, x.via])).toEqual([["erase_account", "system"], ["erase_workspace", "system"]]);
  });
});

describe("retention: 12 months (365 days) after last activity", () => {
  it("purges a page, its decisions, answers, comments, feed entries and blobs once it is 365 days idle", async () => {
    const a = await seat("alice", "ws-ret");
    await publish(a, "old");
    await a.call(`/api/t/${a.tenant}/p/site/pages/old/answers`, { body: { decisionKey: "acceptance", optionId: "accept", expectedSeq: 0, notes: "old note", idempotencyKey: "desktop-old-1" } });
    await publish(a, "busy");
    expect(rows(a.tenant, "receipts")).toBe(1);
    const state = h.tenants.states.get(a.tenant)!;
    expect(state.alarm).toBe(NOW + RETENTION_MS);

    // Activity restarts the clock for "busy" only.
    doNow = NOW + 200 * DAY;
    await a.call(`/api/t/${a.tenant}/p/site/pages/busy/comments`, { body: { body: "still in use" } });

    doNow = NOW + 364 * DAY;
    await h.tenants.instance(a.tenant).alarm();
    expect(rows(a.tenant, "pages")).toBe(2);

    doNow = NOW + 366 * DAY;
    await h.tenants.instance(a.tenant).alarm();
    expect(rows(a.tenant, "pages")).toBe(1);
    expect(rows(a.tenant, "answers")).toBe(0);
    expect(rows(a.tenant, "decisions")).toBe(1);
    expect(rows(a.tenant, "files")).toBe(1);
    expect(blobs(a.tenant).length).toBe(1);
    expect((await a.call(`/api/t/${a.tenant}/p/site/pages/old`)).status).toBe(404);
    expect((await a.call(`/api/t/${a.tenant}/p/site/pages/busy`)).status).toBe(200);
    const db = state.sql.db;
    expect(Number((db.prepare(`SELECT COUNT(*) AS n FROM events WHERE page = 'old'`).get() as { n: number }).n)).toBe(0);
    // The receipt of the old answer is past retention too; nothing of it is left to open.
    expect(rows(a.tenant, "receipts")).toBe(0);
    const dump = JSON.stringify(db.prepare(`SELECT * FROM events`).all()) + JSON.stringify(db.prepare(`SELECT * FROM answers`).all());
    expect(dump).not.toContain("desktop-old-1");
    expect(auditRows(a.tenant).map((x) => x.action)).toEqual(["retention_purge"]);
    // The alarm is re-armed for the surviving page's expiry.
    expect(state.alarm).toBe(NOW + 200 * DAY + RETENTION_MS);

    doNow = NOW + 200 * DAY + RETENTION_MS + DAY;
    await h.tenants.instance(a.tenant).alarm();
    expect(rows(a.tenant, "pages")).toBe(0);
    for (const t of ["answers", "comments", "events", "receipts", "decisions", "files", "versions"]) expect(rows(a.tenant, t), t).toBe(0);
    expect(blobs(a.tenant)).toEqual([]);
  });
});

describe("access control: no read without sign-in", () => {
  it("every API and web read without credentials is refused, and content needs a valid signed token", async () => {
    const a = await seat("alice", "ws-acl");
    await publish(a);
    const t = a.tenant;
    const api = [`/api/me`, `/api/t/${t}/events`, `/api/t/${t}/export`, `/api/t/${t}/p/site/pages/home`, `/api/t/${t}/live`, `/api/t/${t}/p/site/live`];
    for (const path of api) {
      const r = await handleApp(new Request(APP + path), h.env, { now: NOW });
      expect(r.status, path).toBe(401);
      expect(await r.text()).not.toContain("Plan");
    }
    for (const path of [`/t/${t}/inbox`, `/t/${t}/p/site/pages/home`]) {
      const r = await handleApp(new Request(APP + path), h.env, { now: NOW });
      expect(r.status, path).toBe(401);
      expect(await r.text()).not.toContain("Plan");
    }
    for (const [path, method] of [[`/api/t/${t}`, "DELETE"], [`/api/t/${t}/account`, "DELETE"]] as const) {
      const r = await handleApp(new Request(APP + path, { method, headers: { origin: APP, "sec-fetch-site": "same-origin" } }), h.env, { now: NOW });
      expect(r.status, path).toBe(401);
    }
    const signed = (await (await a.call(`/api/t/${t}/p/site/pages/home/content-url`, { body: {} })).json()) as { url: string };
    const unsigned = signed.url.replace(/\/s\/[^/]+\//, "/s/v1.1.1.1." + "0".repeat(64) + "/");
    expect((await handleContent(new Request(unsigned, { headers: { "sec-fetch-dest": "iframe" } }), h.env, { now: NOW })).status).toBe(404);
    expect((await handleContent(new Request(signed.url.replace(/\/s\/[^/]+/, ""), { headers: { "sec-fetch-dest": "iframe" } }), h.env, { now: NOW })).status).toBe(404);
  });

  it("serves nothing over plain http", async () => {
    Object.assign(h.env, { APP_ORIGIN: "http://app.lawh.example", CONTENT_ORIGIN: "http://content.lawh.example" });
    expect((await handleApp(new Request("http://app.lawh.example/healthz"), h.env, { now: NOW })).status).toBe(404);
    expect((await handleContent(new Request("http://content.lawh.example/s/x/v/a/b/c/1/index.html"), h.env, { now: NOW })).status).toBe(404);
    expect(APP.startsWith("https://") && CONTENT.startsWith("https://")).toBe(true);
  });
});

/** Every value of every row of every table of a tenant's SQLite database, as one string. */
function rawDatabase(tenant: string): string {
  const db = h.tenants.states.get(tenant)!.sql.db;
  const tables = db.prepare(`SELECT name FROM sqlite_master WHERE type = 'table'`).all() as { name: string }[];
  return tables.map((t) => JSON.stringify(db.prepare(`SELECT * FROM "${t.name}"`).all(), (_k, v) => (v instanceof Uint8Array ? Buffer.from(v).toString("latin1") : typeof v === "bigint" ? Number(v) : v))).join("\n");
}

describe("crypto-shredding of append-only records", () => {
  async function activity() {
    const a = await seat("alice", "ws-shred");
    const b = await seat("bob", "ws-shred");
    await publish(a);
    await b.call(`/api/t/${b.tenant}/p/site/pages/home/answers`, { body: { decisionKey: "acceptance", optionId: "accept", expectedSeq: 0, notes: "zebra-note", idempotencyKey: "desktop-ans-z" } });
    await b.call(`/api/t/${b.tenant}/p/site/pages/home/comments`, { body: { body: "zebra-comment" } });
    return { a, b };
  }

  it("stores answer notes, comments, the feed's who-and-what and receipts sealed, never in plaintext", async () => {
    const { a, b } = await activity();
    const raw = rawDatabase(a.tenant);
    expect(raw).not.toContain("zebra-note");
    expect(raw).not.toContain("zebra-comment");
    const db = h.tenants.states.get(a.tenant)!.sql.db;
    const events = db.prepare(`SELECT data, sealed FROM events`).all() as { data: string; sealed: string }[];
    for (const e of events) {
      expect(e.data).not.toContain(b.account);
      expect(e.sealed.startsWith("s1.")).toBe(true);
    }
    const receipt = db.prepare(`SELECT response FROM receipts`).get() as { response: string };
    expect(receipt.response.startsWith("s1.")).toBe(true);
    // The API still reads them for members.
    const page = (await (await a.call(`/api/t/${a.tenant}/p/site/pages/home`)).json()) as { comments: { body: string }[] };
    expect(page.comments[0]!.body).toBe("zebra-comment");
    const replay = (await (await b.call(`/api/t/${b.tenant}/p/site/pages/home/answers`, { body: { decisionKey: "acceptance", optionId: "accept", expectedSeq: 0, notes: "zebra-note", idempotencyKey: "desktop-ans-z" } })).json()) as { replayed: boolean; answerSeq: number };
    expect(replay).toMatchObject({ replayed: true, answerSeq: 1 });
  });

  it("an account erasure deletes its key: a surviving copy of its answers, feed entries and receipts can never be read", async () => {
    const { a, b } = await activity();
    const db = h.tenants.states.get(a.tenant)!.sql.db;
    const answers = db.prepare(`SELECT * FROM answers WHERE account = ?`).all(b.account) as Record<string, unknown>[];
    const comments = db.prepare(`SELECT * FROM comments WHERE account = ?`).all(b.account) as Record<string, unknown>[];
    const events = db.prepare(`SELECT * FROM events WHERE actor = ?`).all(b.account) as Record<string, unknown>[];
    const receipts = db.prepare(`SELECT * FROM receipts WHERE account = ?`).all(b.account) as Record<string, unknown>[];
    expect([answers.length, comments.length, events.length, receipts.length]).toEqual([1, 1, 2, 1]);
    expect((db.prepare(`SELECT COUNT(*) AS n FROM data_keys WHERE scope = ?`).get(`account:${b.account}`) as { n: number }).n).toBe(1);

    expect((await b.call(`/api/t/${b.tenant}/account`, { method: "DELETE" })).status).toBe(200);
    expect((db.prepare(`SELECT COUNT(*) AS n FROM data_keys WHERE scope = ?`).get(`account:${b.account}`) as { n: number }).n).toBe(0);
    for (const t of ["answers", "comments", "receipts"]) expect(Number((db.prepare(`SELECT COUNT(*) AS n FROM ${t} WHERE account = ?`).get(b.account) as { n: number }).n), t).toBe(0);
    expect(Number((db.prepare(`SELECT COUNT(*) AS n FROM events WHERE actor = ?`).get(b.account) as { n: number }).n)).toBe(0);

    // Put the old rows back, as if a copy had survived: nothing of them can be opened.
    const restore = (table: string, rows: Record<string, unknown>[]) => {
      for (const r of rows) {
        const cols = Object.keys(r);
        db.exec(`DROP TRIGGER IF EXISTS answers_no_update`);
        db.prepare(`INSERT INTO ${table} (${cols.join(", ")}) VALUES (${cols.map(() => "?").join(", ")})`).run(...(Object.values(r) as never[]));
      }
    };
    restore("answers", answers);
    restore("comments", comments);
    restore("events", events);
    restore("receipts", receipts);
    h.tenants.hibernate();
    const exported = await (await a.call(`/api/t/${a.tenant}/export`)).text();
    expect(exported).not.toContain("zebra-note");
    expect(exported).not.toContain("zebra-comment");
    const page = (await (await a.call(`/api/t/${a.tenant}/p/site/pages/home`)).json()) as { comments: { body: string }[] };
    expect(page.comments.map((c) => c.body)).toEqual([""]);
    const feed = (await (await a.call(`/api/t/${a.tenant}/events`)).json()) as { events: Record<string, unknown>[] };
    for (const e of feed.events.filter((x) => x["kind"] !== "version" || x["account"] !== a.account)) {
      expect(e["account"]).not.toBe(b.account);
      expect(JSON.stringify(e)).not.toContain("zebra");
    }
  });

  it("a workspace erasure deletes every key; old sealed rows stay unreadable after the workspace starts again", async () => {
    const { a } = await activity();
    const db = h.tenants.states.get(a.tenant)!.sql.db;
    const events = db.prepare(`SELECT * FROM events`).all() as Record<string, unknown>[];
    expect((await a.call(`/api/t/${a.tenant}`, { method: "DELETE" })).status).toBe(200);
    expect(Number((db.prepare(`SELECT COUNT(*) AS n FROM data_keys`).get() as { n: number }).n)).toBe(0);
    // The next sign-in provisions a fresh workspace with fresh keys.
    await publish(a, "fresh");
    for (const r of events) {
      const cols = Object.keys(r).filter((c) => c !== "seq");
      db.prepare(`INSERT INTO events (${cols.join(", ")}) VALUES (${cols.map(() => "?").join(", ")})`).run(...(cols.map((c) => r[c]) as never[]));
    }
    h.tenants.hibernate();
    const feed = (await (await a.call(`/api/t/${a.tenant}/events`)).json()) as { events: Record<string, unknown>[] };
    expect(JSON.stringify(feed)).not.toContain("zebra");
    expect(feed.events.filter((e) => e["account"] !== undefined).map((e) => e["page"])).toEqual(["fresh"]);
  });
});

describe("review round 2", () => {
  it("never writes a receipt's response in plaintext, not even inside the write's transaction", async () => {
    const a = await seat("alice", "ws-rcpt");
    const b = await seat("bob", "ws-rcpt");
    await publish(a);
    const state = h.tenants.states.get(a.tenant)!;
    const writes: unknown[][] = [];
    const exec = state.sql.exec.bind(state.sql);
    state.sql.exec = ((query: string, ...bindings: unknown[]) => {
      if (/\b(insert|update)\b[^;]*\breceipts\b/i.test(query)) writes.push(bindings);
      return exec(query, ...bindings);
    }) as typeof state.sql.exec;
    const body = { decisionKey: "acceptance", optionId: "accept", expectedSeq: 0, notes: "quiet", idempotencyKey: "desktop-ans-r" };
    expect((await b.call(`/api/t/${b.tenant}/p/site/pages/home/answers`, { body })).status).toBe(200);
    await publish(a, "second", { ...PAGE, idempotencyKey: "desktop-pub-r" });
    expect(writes.length).toBe(2);
    for (const w of writes) {
      const response = w.find((v) => typeof v === "string" && v.startsWith("s1."));
      expect(response, JSON.stringify(w)).toBeDefined();
      expect(JSON.stringify(w)).not.toContain("accept\"");
    }
    // The plain `ids` column holds ids and counters only; the choice is in the sealed part.
    const row = state.sql.db.prepare(`SELECT ids FROM receipts WHERE op = 'answer'`).get() as { ids: string };
    expect(Object.keys(JSON.parse(row.ids) as object).sort()).toEqual(["answerSeq", "decisionId", "seq"]);
    const replay = (await (await b.call(`/api/t/${b.tenant}/p/site/pages/home/answers`, { body })).json()) as Record<string, unknown>;
    expect(replay).toMatchObject({ replayed: true, answerSeq: 1, settledOption: "accept" });
  });

  it("never creates a data key for an account that is not a member (a write racing an erasure)", async () => {
    const a = await seat("alice", "ws-key");
    await publish(a);
    const db = h.tenants.states.get(a.tenant)!.sql.db;
    const object = h.tenants.instance(a.tenant) as unknown as { sealFor(account: string, purpose: string, plain: string): Promise<string> };
    await expect(object.sealFor("u-gone", "event", "x")).rejects.toThrow();
    expect((db.prepare(`SELECT COUNT(*) AS n FROM data_keys WHERE scope = 'account:u-gone'`).get() as { n: number }).n).toBe(0);
  });

  it("export, erasure and the data-rights lookup never provision a workspace", async () => {
    const a = await seat("alice", "ws-none");
    const written = () => {
      const state = h.tenants.states.get(a.tenant);
      if (!state) return 0;
      const db = state.sql.db;
      const n = (sql: string) => Number((db.prepare(sql).get() as { n: number } | undefined)?.n ?? 0);
      return n(`SELECT COUNT(*) AS n FROM members`) + n(`SELECT COUNT(*) AS n FROM dpop_jtis`) + n(`SELECT COUNT(*) AS n FROM meta WHERE k = 'tenant_id'`);
    };
    expect((await a.call(`/api/me?provision=0`)).status).toBe(404);
    expect((await a.call(`/api/t/${a.tenant}/export`)).status).toBe(404);
    expect((await a.call(`/api/t/${a.tenant}`, { method: "DELETE" })).status).toBe(404);
    expect((await a.call(`/api/t/${a.tenant}/account`, { method: "DELETE" })).status).toBe(404);
    expect(written()).toBe(0);

    // Provisioned, then erased: the same requests do not bring it back.
    expect((await a.call(`/api/me`)).status).toBe(200);
    expect((await a.call(`/api/t/${a.tenant}`, { method: "DELETE" })).status).toBe(200);
    const db = h.tenants.states.get(a.tenant)!.sql.db;
    db.exec(`DELETE FROM dpop_jtis`);
    expect((await a.call(`/api/me?provision=0`)).status).toBe(404);
    expect((await a.call(`/api/t/${a.tenant}/export`)).status).toBe(404);
    expect((await a.call(`/api/t/${a.tenant}`, { method: "DELETE" })).status).toBe(404);
    expect(written()).toBe(0);
    // A provisioned member's lookup answers normally.
    expect((await a.call(`/api/me`)).status).toBe(200);
    expect((await a.call(`/api/me?provision=0`)).status).toBe(200);
  });

  it("serves nothing when the content origin is the app origin", async () => {
    const a = await seat("alice", "ws-same");
    Object.assign(h.env, { CONTENT_ORIGIN: h.env.APP_ORIGIN });
    expect((await a.call(`/api/me`)).status).toBe(404);
  });
});
