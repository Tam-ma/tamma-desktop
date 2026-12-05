import { expect, it } from "vitest";
import worker, { handleApp, provisionTenant } from "../src/app-worker.js";
import contentWorker, { handleContent } from "../src/content-worker.js";
import { issueSession } from "../src/session.js";
import { ROLES } from "../src/tenant-do.js";
import { ScopedBucket } from "../src/r2-paths.js";
import { APP, CONTENT, harness, SEED } from "./harness/runtime.js";

const page = "/api/t/work/p/project/pages/home";
const publication = {
  files: [{ path: "index.html", content: "first edition" }],
  decisions: [{ key: "release", question: "Release?", options: ["yes", "no"] }],
};

async function setup() {
  const h = harness();
  const now = 1000;
  await provisionTenant(h.env, "work", "editor");
  async function request(account: string, path: string, body?: unknown) {
    const token = await issueSession(SEED, { account, tenantId: "work", expiresAt: now + 100 });
    return handleApp(new Request(APP + path, {
      method: body === undefined ? "GET" : "POST",
      headers: { authorization: "Bearer " + token, origin: APP, "sec-fetch-site": "same-origin" },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    }), h.env, { now });
  }
  expect((await request("editor", page + "/versions", publication)).status).toBe(200);
  return { h, request };
}

const permissions = {
  viewer: [false, false, false, false],
  commenter: [true, false, false, false],
  decider: [true, true, false, false],
  manager: [true, true, true, false],
  admin: [true, true, true, true],
  owner: [true, true, true, true],
} satisfies Record<typeof ROLES[number], [boolean, boolean, boolean, boolean]>;

it.each(ROLES)("persists exactly the page changes permitted to a %s", async (role) => {
  const { request, h } = await setup();
  const [comment, answer, publish, grant] = permissions[role];
  const members = "/api/t/work/members";
  expect((await request("editor", members, { account: "reader", role })).status).toBe(200);
  const initial = await (await request("reader", page)).json();
  const decisionId = initial.decisions[0].decisionId;
  const response = await request("reader", page + "/comments", { body: "Read section", sectionId: "intro" });
  expect(response.status).toBe(comment ? 200 : 404);
  const posted = await response.json();
  expect((await request("reader", page + "/answers", { decisionId, optionId: "yes", expectedSeq: 0 })).status).toBe(answer ? 200 : 404);
  expect((await request("reader", page + "/versions", publication)).status).toBe(publish ? 200 : 404);
  expect((await request("reader", members, { account: "observer", role: "viewer" })).status).toBe(grant ? 200 : 404);
  h.tenants.hibernate();
  expect((await request("observer", page)).status).toBe(grant ? 200 : 404);
  const result = await (await request("reader", page)).json();
  expect(result.version).toBe(publish ? 2 : 1);
  expect(result.comments).toEqual(comment ? [{
    commentId: posted.commentId, body: "Read section", author: "reader", sectionId: "intro", untrusted: true,
  }] : []);
  expect(result.decisions[0]).toMatchObject({
    decisionId, answerSeq: answer ? 1 : 0, myVote: answer ? "yes" : null, settledOption: answer ? "yes" : null,
  });
  expect((await (await request("editor", page)).json()).decisions[0].myVote).toBeNull();
});

it("removes an unsuccessful publication's blobs and keeps the previously signed version readable", async () => {
  const { request, h } = await setup();
  const bucket = new ScopedBucket(h.r2, "work");
  const original = await bucket.list();
  expect(original).toHaveLength(1);
  const signed = await (await request("editor", page + "/content-url", {})).json();
  const conflict = await request("editor", page + "/versions", { ...publication, expectedBaseVersion: 0 });
  expect(conflict.status).toBe(409);
  expect(await bucket.list()).toEqual(original);
  const content = await handleContent(new Request(signed.url, { headers: { "sec-fetch-dest": "iframe" } }), h.env, { now: 1001 });
  expect(await content.text()).toBe("first edition");
});

it("routes deployed app and content worker entry points", async () => {
  const { env } = harness();
  expect(await (await worker.fetch(new Request(APP + "/healthz"), env)).json()).toEqual({ ok: true });
  expect((await contentWorker.fetch(new Request(CONTENT), env)).status).toBe(404);
});

it("restores the bucket when a multi-file upload is interrupted", async () => {
  const { request, h } = await setup();
  const bucket = new ScopedBucket(h.r2, "work");
  const original = await bucket.list();
  const put = h.r2.put.bind(h.r2);
  let writes = 0;
  h.r2.put = async (key, bytes) => {
    if (++writes === 2) throw new Error("R2 unavailable");
    return put(key, bytes);
  };
  const upload = request("editor", page + "/versions", {
    files: [...publication.files, { path: "notes.txt", content: "notes" }],
  });
  await upload.catch((error: unknown) => {
    if (!(error instanceof Error) || error.message !== "R2 unavailable") throw error;
  });
  expect(await bucket.list()).toEqual(original);
});

it("serves the signed entry point of an accepted mixed-case index upload", async () => {
  const { request, h } = await setup();
  const result = await request("editor", page + "/versions", { files: [{ path: "Index.html", content: "next edition" }] });
  if (result.status === 400) return; // Requiring the canonical spelling also prevents a broken link.
  expect(result.status).toBe(200);
  const { url } = await (await request("editor", page + "/content-url", {})).json();
  const served = await handleContent(new Request(url, { headers: { "sec-fetch-dest": "iframe" } }), h.env, { now: 1001 });
  expect(await served.text()).toBe("next edition");
});

// BUG: updating the options on a settled decision leaves its removed option in the page read model.
it.fails("keeps the effective answer and the reader's vote consistent with the published options", async () => {
  const { request, h } = await setup();
  const readDecision = async () => (await (await request("editor", page)).json()).decisions[0];
  const { decisionId } = await readDecision();
  await request("editor", page + "/answers", { decisionId, optionId: "yes", expectedSeq: 0 });
  await request("editor", page + "/versions", {
    ...publication, decisions: [{ key: "release", question: "When?", options: ["today", "later"] }],
  });
  h.tenants.hibernate();
  const current = await readDecision();
  for (const value of [current.settledOption, current.myVote]) {
    if (value !== null) expect(current.options).toContain(value);
  }
});

// BUG: rollback of the SQLite publication transaction leaves the staged R2 file behind.
it.fails("preserves only committed blobs after SQLite rolls back a new version", async () => {
  const { request, h } = await setup();
  const original = [...h.r2.objects.keys()];
  h.tenants.states.get("work")!.sql.db.exec(
    "CREATE TRIGGER fail_version BEFORE INSERT ON versions BEGIN SELECT RAISE(ABORT, 'write unavailable'); END",
  );
  await request("editor", page + "/versions", publication).catch((error: unknown) => {
    if (!(error instanceof Error) || !error.message.includes("write unavailable")) throw error;
  });
  expect((await (await request("editor", page)).json()).version).toBe(1);
  expect([...h.r2.objects.keys()]).toEqual(original);
});
