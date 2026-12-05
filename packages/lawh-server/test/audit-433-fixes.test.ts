import { expect, it } from "vitest";
import { drainPendingBlobDeletes, handleApp, provisionTenant } from "../src/app-worker.js";
import { handleContent } from "../src/content-worker.js";
import { issueSession } from "../src/session.js";
import { APP, harness, SEED } from "./harness/runtime.js";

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
        if (body.op === "uncommitted_keys") {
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
