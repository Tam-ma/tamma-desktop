import { expect, it } from "vitest";
import { INTERNAL_TENANT } from "../src/tenant-do.js";
import { harness } from "./harness/runtime.js";

function tenant() {
  const h = harness();
  const call = (body: unknown, tenantId = "team") => h.tenants.instance("team").fetch(new Request("https://tenant.internal/op", {
    method: "POST", headers: { [INTERNAL_TENANT]: tenantId }, body: JSON.stringify(body),
  }));
  return { h, call };
}

it("binds once on successful provisioning and distinguishes malformed and unknown operations", async () => {
  const { call } = tenant();
  expect((await call({ op: "page" })).status).toBe(404);
  expect((await call({}, "")).status).toBe(404);
  expect((await call(null)).status).toBe(400);
  expect((await call({ op: "provision", owner: "" })).status).toBe(400);
  const provision = { op: "provision", owner: "editor" };
  expect(await (await call(provision)).json()).toEqual({ tenantId: "team", grantGeneration: 1 });
  expect((await call(provision)).status).toBe(409);
  expect((await call(provision, "different")).status).toBe(404);
  expect((await call({ op: "other" })).status).toBe(400);
});

it("keeps failed mutations out of the page read model", async () => {
  const { call } = tenant();
  await call({ op: "provision", owner: "editor" });
  const ref = { account: "editor", project: "project", page: "home" };
  const mutate = (op: string, body: object = {}) => call({ ...ref, op, ...body });
  expect((await mutate("publish", { files: {} })).status).toBe(400);
  for (const row of [{ target: "", role: null }, { target: "reader", role: "unknown" }]) {
    expect((await mutate("member_set", row)).status).toBe(400);
  }
  await mutate("publish", { files: [], decisions: [
    null, {}, { key: "ship", question: "Release?", options: ["now", 3, "later"] },
  ] });
  const read = async () => (await mutate("page")).json();
  const { decisions } = await read();
  expect(decisions).toHaveLength(1);
  expect(decisions[0].options).toEqual(["now", "later"]);
  const vote = { decisionId: decisions[0].decisionId, expectedSeq: 0, optionId: "now" };
  for (const change of [{ optionId: 2 }, { optionId: "other" }, { expectedSeq: "0" }]) {
    expect((await mutate("answer", { ...vote, ...change })).status).toBe(400);
  }
  expect((await mutate("answer", { ...vote, decisionId: "absent" })).status).toBe(404);
  for (const comment of [{ body: "" }, { body: "abc", sectionId: 1 }, { body: "abc", sectionId: "" }]) {
    expect((await mutate("comment", comment)).status).toBe(400);
  }
  const posted = await (await mutate("comment", { body: "General comment" })).json();
  const current = await read();
  expect(current.decisions[0]).toMatchObject({ answerSeq: 0, myVote: null });
  expect(current.comments).toEqual([{ commentId: posted.commentId, sectionId: null, body: "General comment", author: "editor", untrusted: true }]);
  expect((await mutate("page", { project: null })).status).toBe(404);
  expect((await mutate("live_access", { project: "missing" })).status).toBe(404);
  await mutate("member_set", { target: "reader", role: "viewer" });
  expect((await mutate("page", { account: "reader" })).status).toBe(200);
  await mutate("member_set", { target: "reader", role: null });
  expect((await mutate("page", { account: "reader" })).status).toBe(404);
});

it("uses initial grant and key epochs when legacy tenant metadata is absent", async () => {
  const { call, h } = tenant();
  await call({ op: "provision", owner: "editor" });
  const ref = { account: "editor", project: "project", page: "home" };
  expect((await call({ ...ref, op: "publish", account: "guest", files: [] })).status).toBe(404);
  const result = await call({ ...ref, op: "publish", files: [{ path: "index.html", mime: "text/html", r2Key: "blob", size: 1, sha256: "digest" }] });
  const ids = await result.json();
  h.tenants.states.get("team")!.sql.db.exec("DELETE FROM meta WHERE k IN ('grant_generation','key_epoch')");
  h.tenants.hibernate();
  expect(await (await call({ ...ref, op: "page" })).json()).toMatchObject({ grantGeneration: 0, keyEpoch: 1 });
  expect(await (await call({ ...ids, op: "content_access", file: "index.html" })).json()).toMatchObject({ grantGeneration: 0, keyEpoch: 1 });
});
