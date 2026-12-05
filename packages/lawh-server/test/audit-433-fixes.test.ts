import { expect, it } from "vitest";
import { handleApp, provisionTenant } from "../src/app-worker.js";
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
