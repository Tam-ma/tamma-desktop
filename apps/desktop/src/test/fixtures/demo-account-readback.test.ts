import { expect, it } from "vitest";
import { normalizeAccounts } from "../../lib/connectors/model";
import { DEFAULT_CONFIG, cloneConfig } from "../../lib/config/studio";
import { obj, type DaemonOp } from "../../lib/ipc/daemon-ops";
import { normalizeLogin } from "../../lib/usage/provider-setup";
import { proposeConfig } from "./assist";
import { DemoTransport } from "./demo-transport";

function host() {
  let time = 100;
  const transport = new DemoTransport({ now: () => time++, autoplay: false });
  return (op: DaemonOp) => transport.request("daemon_call", { op });
}

it("reuses an outstanding sign-in for one account while another has its own session", async () => {
  const call = host();
  const start = async (instance_id: string) => normalizeLogin(obj(await call({ op: "provider_login_start", instance_id }))["login"])!;
  const first = await start("claude-max");
  const other = await start("codex-pro");
  expect((await start("claude-max")).loginId).toBe(first.loginId);
  expect(other.loginId).not.toBe(first.loginId);
  const poll = async () => normalizeLogin(obj(await call({ op: "provider_login_status", instance_id: "claude-max" }))["login"]);
  expect(await poll()).toMatchObject({ loginId: first.loginId, status: "pending" });
  expect(await poll()).toMatchObject({ loginId: first.loginId, status: "completed", verified: true });
  expect(normalizeLogin(obj(await call({ op: "provider_login_status", login_id: other.loginId }))["login"])?.status).toBe("pending");
});

it("keeps distinct active turns ordered and retains the first turn's confirmed cancellation time", async () => {
  const call = host();
  const start = (workflow_id: string) => call({ op: "provider_turn_start", workflow_id, input: "Review", project_id: "docs" });
  const first = obj(await start("one"))["turn_id"] as string;
  await expect(start("one")).rejects.toMatchObject({ code: "DAEMON.CONFLICT" });
  const second = obj(await start("two"))["turn_id"] as string;
  const list = async () => obj(await call({ op: "provider_turn_list" }))["turns"] as { turn_id: string; status: string; finished_at_ms: number | null }[];
  expect((await list()).map(t => t.turn_id)).toEqual([first, second]);
  await call({ op: "provider_turn_cancel", turn_id: first });
  const after = await list();
  expect(after).toMatchObject([{ turn_id: first, status: "cancelled", finished_at_ms: expect.any(Number) },
    { turn_id: second, status: "running", finished_at_ms: null }]);
  expect((await list())[0]?.finished_at_ms).toBe(after[0]?.finished_at_ms);
});

it("replaces the matching connector account on rebind and preserves its neighbor", async () => {
  const call = host();
  const bind = (id: string, username: string) => call({ op: "connector_account_bind", kind: "linear", account_id: id, username, secret: "fixture" });
  await bind("first", "old");
  await bind("other", "team");
  await bind("first", "replacement");
  const accounts = normalizeAccounts(await call({ op: "connector_account_list", kind: "linear" }));
  expect(accounts.filter(a => a.id === "first").map(a => a.login)).toEqual(["replacement"]);
  expect(accounts.find(a => a.id === "other")?.login).toBe("team");
});

it("removes an excluded provider from the role allow-list and retains other ranked models in a proposed edit", () => {
  const before = cloneConfig(DEFAULT_CONFIG);
  before.roles.coder = { allow: ["zhipu", "anthropic"], deny: [] };
  before.tasks.coding = ["zhipu/glm-4.6", "anthropic/claude-sonnet", "google/gemini-pro"];
  const result = proposeConfig(before, "never assign coding to glm then prefer gemini for coding");
  expect(result.notUnderstood).toEqual([]);
  expect(result.config.tasks.coding).toEqual(["google/gemini-pro", "anthropic/claude-sonnet"]);
  expect(result.config.roles.coder).toEqual({ allow: ["anthropic"], deny: ["zhipu"] });
  expect(result.changes.map(c => c.path)).toEqual(expect.arrayContaining(["roles.coder.allow", "roles.coder.deny", "tasks.coding"]));
  expect(before.roles.coder.allow).toEqual(["zhipu", "anthropic"]);
});
