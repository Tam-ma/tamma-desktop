import { expect, it } from "vitest";
import { drainPendingBlobDeletes, handleApp, provisionTenant } from "../src/app-worker.js";
import { handleContent } from "../src/content-worker.js";
import { ulid } from "../src/ids.js";
import { blobKey } from "../src/r2-paths.js";
import { issueSession } from "../src/session.js";
import { INTERNAL_TENANT, TenantDO } from "../src/tenant-do.js";
import { APP, FakeNamespace, harness, SEED } from "./harness/runtime.js";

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
    return handleApp(
      new Request(APP + path, {
        method: body === undefined ? "GET" : "POST",
        headers: { authorization: "Bearer " + token, origin: APP, "sec-fetch-site": "same-origin" },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      }),
      h.env,
      { now },
    );
  }
  expect((await request("editor", page + "/versions", publication)).status).toBe(200);
  return { h, request };
}

it("clears removed option from settled answer and reader vote across republish and hibernation", async () => {
  const { request, h } = await setup();
  const readDecision = async (account = "editor") => (await (await request(account, page)).json()).decisions[0];
  const { decisionId } = await readDecision();
  expect((await request("editor", page + "/answers", { decisionId, optionId: "yes", expectedSeq: 0 })).status).toBe(200);
  expect(
    (
      await request("editor", page + "/versions", {
        ...publication,
        decisions: [{ key: "release", question: "When?", options: ["today", "later"] }],
      })
    ).status,
  ).toBe(200);
  h.tenants.hibernate();
  const current = await readDecision();
  expect(current.options).toEqual(["today", "later"]);
  expect(current.settledOption).toBeNull();
  expect(current.myVote).toBeNull();
  for (const value of [current.settledOption, current.myVote]) {
    if (value !== null) expect(current.options).toContain(value);
  }
  // Persisted row in SQLite also cleared settled_option.
  const persisted = h.tenants.states
    .get("work")!
    .sql.exec("SELECT settled_option FROM decisions WHERE decision_id = ?", decisionId)
    .one();
  expect(persisted["settled_option"]).toBeNull();
  // Voting on a current option continues monotonically from answerSeq.
  expect(
    (await request("editor", page + "/answers", { decisionId, optionId: "today", expectedSeq: current.answerSeq })).status,
  ).toBe(200);
  h.tenants.hibernate();
  const revoted = await readDecision();
  expect(revoted.settledOption).toBe("today");
  expect(revoted.myVote).toBe("today");
  expect(revoted.answerSeq).toBe(current.answerSeq + 1);
});

it("preserves valid votes and settled answers for retained options while clearing removed ones", async () => {
  const { request, h } = await setup();
  expect((await request("editor", "/api/t/work/members", { account: "reviewer", role: "decider" })).status).toBe(200);
  const readDecision = async (account: string) => (await (await request(account, page)).json()).decisions[0];
  const { decisionId } = await readDecision("editor");

  // editor votes "yes" (seq 1), reviewer votes "no" (seq 2 -> settled "no").
  expect((await request("editor", page + "/answers", { decisionId, optionId: "yes", expectedSeq: 0 })).status).toBe(200);
  expect((await request("reviewer", page + "/answers", { decisionId, optionId: "no", expectedSeq: 1 })).status).toBe(200);

  // Republish retaining "yes" and removing "no".
  expect(
    (
      await request("editor", page + "/versions", {
        ...publication,
        decisions: [{ key: "release", question: "Release?", options: ["yes", "later"] }],
      })
    ).status,
  ).toBe(200);
  h.tenants.hibernate();

  const editorView = await readDecision("editor");
  expect(editorView.settledOption).toBeNull();
  expect(editorView.myVote).toBe("yes");

  const reviewerView = await readDecision("reviewer");
  expect(reviewerView.settledOption).toBeNull();
  expect(reviewerView.myVote).toBeNull();

  // Settle on "yes" and republish still retaining "yes": both settledOption and myVote remain intact.
  expect((await request("editor", page + "/answers", { decisionId, optionId: "yes", expectedSeq: 2 })).status).toBe(200);
  expect(
    (
      await request("editor", page + "/versions", {
        ...publication,
        decisions: [{ key: "release", question: "Still release?", options: ["yes", "defer"] }],
      })
    ).status,
  ).toBe(200);
  h.tenants.hibernate();
  const retained = await readDecision("editor");
  expect(retained.settledOption).toBe("yes");
  expect(retained.myVote).toBe("yes");
});

it("hydrates safely if a legacy persisted settled_option is not in current options", async () => {
  const { request, h } = await setup();
  const { decisionId } = (await (await request("editor", page)).json()).decisions[0];
  h.tenants.states
    .get("work")!
    .sql.db.exec(`UPDATE decisions SET settled_option = 'removed_option' WHERE decision_id = '${decisionId}'`);
  h.tenants.hibernate();
  const current = (await (await request("editor", page)).json()).decisions[0];
  expect(current.settledOption).toBeNull();
});

it("deletes newly staged R2 blobs and preserves original version when SQLite publish rolls back", async () => {
  const { request, h } = await setup();
  const original = [...h.r2.objects.keys()];
  const signed = await (await request("editor", page + "/content-url", {})).json();
  h.tenants.states
    .get("work")!
    .sql.db.exec("CREATE TRIGGER fail_version BEFORE INSERT ON versions BEGIN SELECT RAISE(ABORT, 'write unavailable'); END");

  await expect(
    request("editor", page + "/versions", {
      files: [
        { path: "index.html", content: "second edition" },
        { path: "notes.txt", content: "extra file" },
      ],
    }),
  ).rejects.toThrow("write unavailable");

  expect((await (await request("editor", page)).json()).version).toBe(1);
  expect([...h.r2.objects.keys()]).toEqual(original);
  const content = await handleContent(
    new Request(signed.url, { headers: { "sec-fetch-dest": "iframe" } }),
    h.env,
    { now: 1001 },
  );
  expect(await content.text()).toBe("first edition");
});

it("preserves committed version 2 blobs when TenantDO reply is lost in transit", async () => {
  const { request, h } = await setup();
  const originalGet = h.tenants.get.bind(h.tenants);
  h.tenants.get = (id) => {
    const stub = originalGet(id);
    return {
      async fetch(req: Request) {
        const cloned = req.clone();
        const body = (await cloned.json()) as { op?: string };
        const response = await stub.fetch(req);
        if (body.op === "publish") {
          // Simulate SQLite committing version 2 inside the DO, then losing the RPC reply.
          throw new Error("DO reply lost in transit");
        }
        return response;
      },
    };
  };

  await expect(
    request("editor", page + "/versions", {
      files: [
        { path: "index.html", content: "second edition" },
        { path: "notes.txt", content: "committed asset" },
      ],
    }),
  ).rejects.toThrow("DO reply lost in transit");

  // Restore normal transport; version 2 was committed and its blobs must remain intact.
  h.tenants.get = originalGet;
  expect((await (await request("editor", page)).json()).version).toBe(2);
  const signed = await (await request("editor", page + "/content-url", {})).json();
  const htmlRes = await handleContent(
    new Request(signed.url, { headers: { "sec-fetch-dest": "iframe" } }),
    h.env,
    { now: 1001 },
  );
  expect(htmlRes.status).toBe(200);
  expect(await htmlRes.text()).toBe("second edition");
  const assetRes = await handleContent(
    new Request(new URL("notes.txt", signed.url).href, { headers: { "sec-fetch-dest": "empty" } }),
    h.env,
    { now: 1001 },
  );
  expect(assetRes.status).toBe(200);
  expect(await assetRes.text()).toBe("committed asset");
});

it("does not delete staged blobs when publish reply is lost and DO reconciliation is also unreachable", async () => {
  const { request, h } = await setup();
  const originalGet = h.tenants.get.bind(h.tenants);
  h.tenants.get = (id) => {
    const stub = originalGet(id);
    return {
      async fetch(req: Request) {
        const body = (await req.clone().json()) as { op?: string };
        if (body.op === "publish") {
          await stub.fetch(req);
          throw new Error("DO reply lost");
        }
        if (body.op === "abort_publish") {
          throw new Error("DO temporarily unreachable");
        }
        return stub.fetch(req);
      },
    };
  };

  await expect(
    request("editor", page + "/versions", {
      files: [{ path: "index.html", content: "second edition unreachable reconcile" }],
    }),
  ).rejects.toThrow("DO reply lost");

  h.tenants.get = originalGet;
  expect((await (await request("editor", page)).json()).version).toBe(2);
  const signed = await (await request("editor", page + "/content-url", {})).json();
  const htmlRes = await handleContent(
    new Request(signed.url, { headers: { "sec-fetch-dest": "iframe" } }),
    h.env,
    { now: 1001 },
  );
  expect(htmlRes.status).toBe(200);
  expect(await htmlRes.text()).toBe("second edition unreachable reconcile");
});

it("records failed R2 rollback deletes without masking publish errors and sweeps them on next publish", async () => {
  const { request, h } = await setup();
  const original = [...h.r2.objects.keys()];
  const realDelete = h.r2.delete.bind(h.r2);
  h.r2.delete = async () => {
    throw new Error("R2 delete outage");
  };

  // Confirmed 409 conflict: response is preserved even though R2 delete fails.
  const conflict = await request("editor", page + "/versions", {
    files: [{ path: "index.html", content: "conflicting edition" }],
    expectedBaseVersion: 0,
  });
  expect(conflict.status).toBe(409);
  expect(await conflict.json()).toEqual({ error: "CONFLICT", currentVersion: 1 });

  // Orphaned staged blob is still in R2 and durably queued in SQLite across hibernation.
  const orphanKeys = [...h.r2.objects.keys()].filter((k) => !original.includes(k));
  expect(orphanKeys).toHaveLength(1);
  h.tenants.hibernate();
  const queued = h.tenants.states
    .get("work")!
    .sql.exec("SELECT r2_key FROM pending_blob_deletes")
    .toArray()
    .map((r) => r["r2_key"]);
  expect(queued).toEqual(orphanKeys);

  // Restore R2 delete; the next publish automatically drains the pending orphan.
  h.r2.delete = realDelete;
  const published = await request("editor", page + "/versions", {
    files: [{ path: "index.html", content: "second edition" }],
    expectedBaseVersion: 1,
  });
  expect(published.status).toBe(200);
  expect(h.r2.objects.has(orphanKeys[0]!)).toBe(false);
  expect(
    h.tenants.states
      .get("work")!
      .sql.exec("SELECT r2_key FROM pending_blob_deletes")
      .toArray(),
  ).toEqual([]);
  // Version 1 + Version 2 blobs remain intact (2 total).
  expect(h.r2.objects.size).toBe(2);
});

it("records failed R2 deletes on thrown SQLite rollback and drains them via explicit sweep", async () => {
  const { request, h } = await setup();
  const original = [...h.r2.objects.keys()];
  const realDelete = h.r2.delete.bind(h.r2);
  h.r2.delete = async () => {
    throw new Error("R2 delete outage");
  };
  h.tenants.states
    .get("work")!
    .sql.db.exec("CREATE TRIGGER fail_version BEFORE INSERT ON versions BEGIN SELECT RAISE(ABORT, 'write unavailable'); END");

  await expect(
    request("editor", page + "/versions", {
      files: [
        { path: "index.html", content: "failed edition" },
        { path: "extra.txt", content: "extra" },
      ],
    }),
  ).rejects.toThrow("write unavailable");

  const orphanKeys = [...h.r2.objects.keys()].filter((k) => !original.includes(k));
  expect(orphanKeys).toHaveLength(2);
  h.tenants.hibernate();

  // Restore R2 delete and run explicit sweep.
  h.r2.delete = realDelete;
  const swept = await drainPendingBlobDeletes(h.env, "work");
  expect(swept.failed).toEqual([]);
  expect(new Set(swept.deleted)).toEqual(new Set(orphanKeys));
  expect([...h.r2.objects.keys()]).toEqual(original);
  expect(
    h.tenants.states
      .get("work")!
      .sql.exec("SELECT r2_key FROM pending_blob_deletes")
      .toArray(),
  ).toEqual([]);
});

it("resolves duplicate decision keys to the last spec before clearing settledOption", async () => {
  const { request, h } = await setup();
  const readDecision = async (account = "editor") => (await (await request(account, page)).json()).decisions[0];
  const { decisionId } = await readDecision();
  expect((await request("editor", page + "/answers", { decisionId, optionId: "yes", expectedSeq: 0 })).status).toBe(200);

  // First spec for "release" omits "yes", last spec retains "yes": settledOption and myVote must be preserved.
  expect(
    (
      await request("editor", page + "/versions", {
        ...publication,
        decisions: [
          { key: "release", question: "Draft question?", options: ["later", "never"] },
          { key: "release", question: "Final question?", options: ["yes", "later"] },
        ],
      })
    ).status,
  ).toBe(200);
  h.tenants.hibernate();

  const preserved = await readDecision();
  expect(preserved.question).toBe("Final question?");
  expect(preserved.options).toEqual(["yes", "later"]);
  expect(preserved.settledOption).toBe("yes");
  expect(preserved.myVote).toBe("yes");
  const persisted = h.tenants.states
    .get("work")!
    .sql.exec("SELECT settled_option FROM decisions WHERE decision_id = ?", decisionId)
    .one();
  expect(persisted["settled_option"]).toBe("yes");

  // Reverse order: first retains "yes", last omits "yes" -> settledOption and myVote must be cleared.
  expect(
    (
      await request("editor", page + "/versions", {
        ...publication,
        decisions: [
          { key: "release", question: "Still yes?", options: ["yes", "later"] },
          { key: "release", question: "No longer yes?", options: ["later", "never"] },
        ],
      })
    ).status,
  ).toBe(200);
  h.tenants.hibernate();

  const cleared = await readDecision();
  expect(cleared.question).toBe("No longer yes?");
  expect(cleared.options).toEqual(["later", "never"]);
  expect(cleared.settledOption).toBeNull();
  expect(cleared.myVote).toBeNull();
});

it("fences publishId durably so a late in-flight publish cannot commit after reconciliation deletes staged blobs", async () => {
  const { request, h } = await setup();
  const original = [...h.r2.objects.keys()];
  const signed = await (await request("editor", page + "/content-url", {})).json();
  let delayedPublishRequest: Request | null = null;
  const originalGet = h.tenants.get.bind(h.tenants);

  h.tenants.get = (id) => {
    const stub = originalGet(id);
    return {
      async fetch(req: Request) {
        const body = (await req.clone().json()) as { op?: string };
        if (body.op === "publish") {
          // Simulate publish still in-flight when the Worker times out and runs reconciliation.
          delayedPublishRequest = req.clone();
          throw new Error("DO RPC timed out while publish in-flight");
        }
        return stub.fetch(req);
      },
    };
  };

  await expect(
    request("editor", page + "/versions", {
      files: [{ path: "index.html", content: "second edition raced" }],
    }),
  ).rejects.toThrow("DO RPC timed out while publish in-flight");

  expect(delayedPublishRequest).not.toBeNull();
  // Reconciliation fenced publishId and deleted the staged blob.
  expect([...h.r2.objects.keys()]).toEqual(original);

  // Fence survives DO hibernation before the delayed publish finally arrives.
  h.tenants.get = originalGet;
  h.tenants.hibernate();
  const lateResponse = await h.tenants.instance("work").fetch(delayedPublishRequest!);
  expect(lateResponse.status).toBe(409);
  expect(await lateResponse.json()).toEqual({ error: "CONFLICT", reason: "PUBLISH_ABORTED" });

  // Version 1 remains active and readable; no broken version 2 was committed.
  expect((await (await request("editor", page)).json()).version).toBe(1);
  const content = await handleContent(
    new Request(signed.url, { headers: { "sec-fetch-dest": "iframe" } }),
    h.env,
    { now: 1001 },
  );
  expect(content.status).toBe(200);
  expect(await content.text()).toBe("first edition");
});

it("fences expired pre-registered staged keys before draining so a stalled publish cannot commit afterwards", async () => {
  let doNow = 10_000;
  const h = harness();
  const clockedTenants = new FakeNamespace((s) => new TenantDO(s, h.env, { now: () => doNow }));
  const env = { ...h.env, TENANT_DO: clockedTenants };
  await provisionTenant(env, "work", "editor");
  const token = await issueSession(SEED, { account: "editor", tenantId: "work", expiresAt: 100_000 });
  const callApp = (path: string, body?: unknown) =>
    handleApp(
      new Request(APP + path, {
        method: body === undefined ? "GET" : "POST",
        headers: { authorization: "Bearer " + token, origin: APP, "sec-fetch-site": "same-origin" },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      }),
      env,
      { now: 1000 },
    );
  expect((await callApp(page + "/versions", publication)).status).toBe(200);

  let stalledPublishReq: Request | null = null;
  const originalGet = clockedTenants.get.bind(clockedTenants);
  clockedTenants.get = (id) => {
    const stub = originalGet(id);
    return {
      async fetch(req: Request) {
        const body = (await req.clone().json()) as { op?: string };
        if (body.op === "publish") {
          stalledPublishReq = req.clone();
          throw new Error("worker crashed before publish reached DO");
        }
        if (body.op === "abort_publish") {
          throw new Error("DO unreachable during abort");
        }
        return stub.fetch(req);
      },
    };
  };

  await expect(callApp(page + "/versions", { files: [{ path: "index.html", content: "stalled" }] })).rejects.toThrow(
    "worker crashed before publish reached DO",
  );
  clockedTenants.get = originalGet;

  // Before the grace period elapses, drain must NOT delete the in-flight staged blob.
  expect(h.r2.objects.size).toBe(2);
  expect(await drainPendingBlobDeletes(env, "work")).toEqual({ deleted: [], failed: [] });
  expect(h.r2.objects.size).toBe(2);

  // After the grace period expires, drain fences publishId and deletes the orphan blob.
  doNow += 16 * 60 * 1000;
  const swept = await drainPendingBlobDeletes(env, "work");
  expect(swept.deleted).toHaveLength(1);
  expect(swept.failed).toEqual([]);
  expect(h.r2.objects.size).toBe(1);

  // When the stalled publish eventually arrives, it is rejected cleanly.
  clockedTenants.hibernate();
  const late = await clockedTenants.instance("work").fetch(stalledPublishReq!);
  expect(late.status).toBe(409);
  expect(await late.json()).toEqual({ error: "CONFLICT", reason: "PUBLISH_ABORTED" });
  expect((await (await callApp(page)).json()).version).toBe(1);
});

it("never deletes an active committed files.r2_key through drainPendingBlobDeletes or enqueue_blob_deletes", async () => {
  const { request, h } = await setup();
  const [committedKey] = [...h.r2.objects.keys()];
  expect(committedKey).toBeDefined();
  const signed = await (await request("editor", page + "/content-url", {})).json();

  // Passing an extra runtime argument to drainPendingBlobDeletes cannot bypass SQLite.
  const extraArgResult = await (
    drainPendingBlobDeletes as (
      env: typeof h.env,
      tenantId: string,
      unsafeKeys?: readonly string[],
    ) => Promise<{ deleted: string[]; failed: string[] }>
  )(h.env, "work", [committedKey!]);
  expect(extraArgResult).toEqual({ deleted: [], failed: [] });
  expect(h.r2.objects.has(committedKey!)).toBe(true);

  // Direct enqueue_blob_deletes rejects committed keys.
  const enq = await h.tenants.instance("work").fetch(
    new Request("https://tenant.internal/op", {
      method: "POST",
      headers: { [INTERNAL_TENANT]: "work", "content-type": "application/json" },
      body: JSON.stringify({ op: "enqueue_blob_deletes", keys: [committedKey!] }),
    }),
  );
  expect(await enq.json()).toEqual({ enqueued: 0 });

  // Even if a stale row for a committed key exists in pending_blob_deletes, drain will never delete it from R2.
  h.tenants.states
    .get("work")!
    .sql.exec("INSERT INTO pending_blob_deletes (r2_key, created_at, eligible_at) VALUES (?, 0, 0)", committedKey!);
  expect(await drainPendingBlobDeletes(h.env, "work")).toEqual({ deleted: [], failed: [] });
  expect(h.r2.objects.has(committedKey!)).toBe(true);

  const content = await handleContent(
    new Request(signed.url, { headers: { "sec-fetch-dest": "iframe" } }),
    h.env,
    { now: 1001 },
  );
  expect(content.status).toBe(200);
  expect(await content.text()).toBe("first edition");
});

it("drains orphan blobs after a 409 rollback even when R2 delete fails and DO returns 503 for post-409 calls", async () => {
  const { request, h } = await setup();
  const original = [...h.r2.objects.keys()];
  const realDelete = h.r2.delete.bind(h.r2);
  h.r2.delete = async () => {
    throw new Error("R2 delete outage");
  };

  let failPostConflictCalls = false;
  const originalGet = h.tenants.get.bind(h.tenants);
  h.tenants.get = (id) => {
    const stub = originalGet(id);
    return {
      async fetch(req: Request) {
        const body = (await req.clone().json()) as { op?: string };
        if (failPostConflictCalls && body.op !== "publish") {
          return new Response("service unavailable", { status: 503 });
        }
        const res = await stub.fetch(req);
        if (body.op === "publish" && res.status === 409) {
          // Immediately after returning 409, DO returns 503 for any post-409 enqueue/ack calls.
          failPostConflictCalls = true;
        }
        return res;
      },
    };
  };

  const conflict = await request("editor", page + "/versions", {
    files: [{ path: "index.html", content: "conflicting 503 edition" }],
    expectedBaseVersion: 0,
  });
  expect(conflict.status).toBe(409);
  expect(await conflict.json()).toEqual({ error: "CONFLICT", currentVersion: 1 });

  const orphanKeys = [...h.r2.objects.keys()].filter((k) => !original.includes(k));
  expect(orphanKeys).toHaveLength(1);

  // Restore both R2 and DO across hibernation: pre-registered key is already eligible and drained.
  h.r2.delete = realDelete;
  h.tenants.get = originalGet;
  h.tenants.hibernate();

  const swept = await drainPendingBlobDeletes(h.env, "work");
  expect(swept).toEqual({ deleted: orphanKeys, failed: [] });
  expect([...h.r2.objects.keys()]).toEqual(original);
  expect(
    h.tenants.states
      .get("work")!
      .sql.exec("SELECT r2_key FROM pending_blob_deletes")
      .toArray(),
  ).toEqual([]);
});

it("paginates past 100 failing pending blob deletes so the 101st deletable key is not starved", async () => {
  const { h } = await setup();
  const original = [...h.r2.objects.keys()];
  const failingKeys: string[] = [];
  for (let i = 0; i < 100; i += 1) {
    const key = blobKey("work", "a".repeat(64), ulid(1000 + i));
    failingKeys.push(key);
    await h.r2.put(key, new TextEncoder().encode(`stuck-${i}`).buffer);
  }
  const deletableKey = blobKey("work", "f".repeat(64), ulid(2000));
  await h.r2.put(deletableKey, new TextEncoder().encode("deletable-101").buffer);

  const enqueueRes = await h.tenants.instance("work").fetch(
    new Request("https://tenant.internal/op", {
      method: "POST",
      headers: { [INTERNAL_TENANT]: "work", "content-type": "application/json" },
      body: JSON.stringify({ op: "enqueue_blob_deletes", keys: [...failingKeys, deletableKey] }),
    }),
  );
  expect(enqueueRes.status).toBe(200);
  expect(await enqueueRes.json()).toEqual({ enqueued: 101 });

  const failingSet = new Set(failingKeys);
  const realDelete = h.r2.delete.bind(h.r2);
  h.r2.delete = async (key: string) => {
    if (failingSet.has(key)) throw new Error("persistent R2 delete error");
    return realDelete(key);
  };

  const swept = await drainPendingBlobDeletes(h.env, "work");
  expect(swept.deleted).toEqual([deletableKey]);
  expect(swept.failed).toHaveLength(100);
  expect(h.r2.objects.has(deletableKey)).toBe(false);
  expect(h.r2.objects.has(original[0]!)).toBe(true);

  // Failing keys had their attempts rotated so new keys with 0 attempts are prioritized first.
  const attemptCounts = h.tenants.states
    .get("work")!
    .sql.exec("SELECT DISTINCT attempts FROM pending_blob_deletes")
    .toArray()
    .map((r) => r["attempts"]);
  expect(attemptCounts).toEqual([1]);

  // A subsequent deletable key (attempts = 0) is picked up in the very first batch ahead of attempts = 1 keys.
  const nextDeletable = blobKey("work", "f".repeat(64), ulid(3000));
  await h.r2.put(nextDeletable, new TextEncoder().encode("deletable-next").buffer);
  await h.tenants.instance("work").fetch(
    new Request("https://tenant.internal/op", {
      method: "POST",
      headers: { [INTERNAL_TENANT]: "work", "content-type": "application/json" },
      body: JSON.stringify({ op: "enqueue_blob_deletes", keys: [nextDeletable] }),
    }),
  );
  const swept2 = await drainPendingBlobDeletes(h.env, "work");
  expect(swept2.deleted).toEqual([nextDeletable]);
  expect(h.r2.objects.has(nextDeletable)).toBe(false);
});
