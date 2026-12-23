import { expect, it } from "vitest";
import { applyBatch, initialDaemonState } from "../../lib/stores/reducer";
import { parseTutorialMatrix, parseTutorialStatus } from "../../lib/tutorial/model";
import { arr, obj, s, type ApprovalDecisionWire, type DaemonOp } from "../../lib/ipc/daemon-ops";
import { normalizeDocuments, receiptFromLinear } from "../../lib/connectors/model";
import { normalizeTurnPage } from "../../lib/usage/provider-setup";
import { extractRemoteTransportSettings, normalizeRemoteStatus } from "../../lib/devices/model";
import { DemoTransport } from "./demo-transport";

function session() {
  const transport = new DemoTransport({ now: () => 1000, autoplay: false });
  return (op: DaemonOp) => transport.request("daemon_call", { op });
}

const outcomes = { allow_once: false, deny: true, allow_always: false, deny_always: true } satisfies Record<ApprovalDecisionWire, boolean>;
it.each(Object.keys(outcomes) as ApprovalDecisionWire[])("commits %s against the request read from the pending page", async (decision) => {
  const call = session();
  const turn = obj(await call({ op: "provider_turn_start", workflow_id: "run", input: "Review changes" }));
  const id = s(turn["turn_id"]);
  const page = () => call({ op: "provider_turn_events", turn_id: id }).then(normalizeTurnPage);
  const pending = await page();
  expect(pending.approvals).toHaveLength(1);
  const wrong = { op: "provider_approval_respond", turn_id: id, request_id: "missing", decision } as const;
  await expect(call(wrong)).rejects.toMatchObject({ code: "DAEMON.NOT_FOUND" });
  expect((await page()).approvals).toEqual(pending.approvals);
  const response = { ...wrong, request_id: pending.approvals[0]!.requestId };
  await call(response);
  const next = normalizeTurnPage(await call({ op: "provider_turn_events", turn_id: id, after_seq: pending.nextAfterSeq }));
  expect(next.status).toBe("completed");
  expect(next.approvals).toEqual([]);
  expect(next.events.find((e) => e.type === "tool_call_completed")?.isError).toBe(outcomes[decision]);
  await expect(call(response)).rejects.toMatchObject({ code: "DAEMON.NOT_FOUND" });
});

it("reconciles a retried document publication using its visible receipt", async () => {
  const call = session();
  const docs = normalizeDocuments(await call({ op: "document_list" }));
  const document = docs.find((d) => d.state === "accepted")!;
  const op = { op: "linear_doc_publish", document_id: document.id, linear_project_id: "work" } as const;
  await expect(call(op)).rejects.toMatchObject({ code: "GOVERNANCE.CONFIRMATION_REQUIRED" });
  const created = receiptFromLinear(await call({ ...op, confirmed: true }), 1);
  const repeat = receiptFromLinear(await call({ ...op, confirmed: true }), 2);
  expect(created.status).toBe("created");
  expect(repeat).toMatchObject({ status: "unchanged", reference: created.reference });
  expect(await call({ op: "linear_doc_reconcile", publication_id: repeat.reference })).toMatchObject({ publication_id: created.reference });
});

const liveOnly = [
  { op: "saqr_host_bundle" }, { op: "device_pair_start" }, { op: "device_pair_approve", request_id: "request" },
  { op: "device_pair_reject", request_id: "request" }, { op: "device_revoke", device_id: "phone" },
  { op: "device_peer_connect", uri: "tamma://pair/fixture" }, { op: "device_peer_complete", pairing_id: "request", sas: "TEST" },
] satisfies DaemonOp[];
it.each(liveOnly)("refuses $op offline without creating a pairing or a device", async (op) => {
  const call = session();
  await expect(call(op)).rejects.toMatchObject({ code: "SAQR.UNAVAILABLE" });
  expect(arr(obj(await call({ op: "device_pair_pending" }))["pending"])).toEqual([]);
  expect(await call({ op: "device_list" })).toEqual({ devices: [] });
});

it.each(["remote_status", "saqr_status"] as const)("reads the offline route status from %s", async (op) => {
  const status = normalizeRemoteStatus(await session()({ op }));
  expect(status).toMatchObject({ sessions: 0, routes: [], activeRoute: null, devices: { active: 0 } });
});

it("persists LAN and relay choices for the settings reader", async () => {
  const call = session();
  await call({ op: "remote_config_set", lan_enabled: true, relay_enabled: true, relay_url: "https://relay.example.test" });
  expect(extractRemoteTransportSettings(await call({ op: "remote_config_get" }))).toMatchObject({
    lanEnabled: true, relayEnabled: true, relayUrl: "https://relay.example.test",
  });
});

it("reads the same custom LAN endpoint that the fixture acknowledged", async () => {
  const call = session();
  await call({ op: "remote_config_set", lan_enabled: true, lan_bind: "127.0.0.1", lan_port: 5000, relay_enabled: false });
  expect(extractRemoteTransportSettings(await call({ op: "remote_config_get" }))).toMatchObject({ lanBind: "127.0.0.1", lanPort: 5000 });
});

const nativeConsent = [
  { op: "computer_use_lease_acquire", thread_id: "thread", window_id: 2, allowed_actions: [] },
  { op: "computer_use_mode_set", mode: "confirm_each_mutation" },
  { op: "computer_use_human_input", signal: { signal: "screen_locked" } },
  { op: "computer_use_reconcile", action_id: "action" },
  { op: "device_session_resume", thread_id: "thread", session_id: "session" },
  { op: "browser_profile_delete", profile_id: "profile" },
] satisfies DaemonOp[];
it.each(nativeConsent)("requires native consent for $op", async (op) => {
  await expect(session()(op)).rejects.toMatchObject({ code: "CONSENT.UNAVAILABLE" });
});

it("reads provider sign-in and environment changes back through the account list", async () => {
  const call = session();
  const instance_id = "local-test";
  const create = { op: "provider_account_register", instance_id, driver: "codex" } as const;
  await call(create);
  await expect(call(create)).rejects.toMatchObject({ code: "DAEMON.CONFLICT" });
  const read = async () => arr(await call({ op: "provider_account_list" })).map(obj).find((i) => i["instance_id"] === instance_id);
  await call({ op: "provider_account_env_set", instance_id, name: "REGION", value: "test", secret: false });
  expect((await read())?.["environment"]).toEqual([{ name: "REGION", value: "test", secret: false }]);
  await call({ op: "provider_account_env_set", instance_id, name: "REGION", value: "example", secret: true });
  expect((await read())?.["environment"]).toEqual([{ name: "REGION", set: true, secret: true }]);
  await call({ op: "provider_account_env_remove", instance_id, name: "REGION" });
  expect((await read())?.["environment"]).toEqual([]);
  await call({ op: "provider_account_credential_set", instance_id, credential: { source: "env", var: "EXAMPLE" } });
  expect(await read()).toMatchObject({ state: "active", credential_env_var: "EXAMPLE" });
  await call({ op: "provider_account_signout", instance_id });
  expect(await read()).toMatchObject({ state: "auth_required", credential_configured: false });
  const started = obj(await call({ op: "provider_login_start", instance_id }));
  const login_id = s(obj(started["login"])["login_id"]);
  await call({ op: "provider_login_cancel", login_id });
  expect(await call({ op: "provider_login_status", login_id })).toMatchObject({ login: { status: "cancelled" } });
  await call({ op: "provider_account_remove", instance_id });
  expect(await read()).toBeUndefined();
  await expect(call({ op: "provider_account_signout", instance_id })).rejects.toMatchObject({ code: "DAEMON.NOT_FOUND" });
});

it("queues steering before cancellation and refuses later steering on the same turn", async () => {
  const call = session();
  const turn_id = s(obj(await call({ op: "provider_turn_start", workflow_id: "wf", input: "Review" }))["turn_id"]);
  const steer = { op: "provider_turn_steer", turn_id, input: "More detail" } as const;
  await call(steer);
  await call({ op: "provider_turn_cancel", turn_id });
  await expect(call(steer)).rejects.toMatchObject({ code: "DAEMON.CONFLICT" });
  const page = normalizeTurnPage(await call({ op: "provider_turn_events", turn_id }));
  expect(page.status).toBe("cancelled");
  expect(page.events.filter((e) => e.type === "steer_queued")).toHaveLength(1);
});

it("retains terminal size only after the lease holder resizes the new terminal", async () => {
  const call = session();
  const spawned = obj(await call({ op: "pty_spawn", cwd: "/work/test" }));
  const terminal_id = s(obj(spawned["terminal"])["terminal_id"]);
  const resize = { op: "pty_resize", terminal_id, fence: 0, frame: 1, cols: 120, rows: 40 } as const;
  await expect(call(resize)).rejects.toMatchObject({ code: "DAEMON.RPC_ERROR" });
  const grant = obj(await call({ op: "pty_lease_acquire", terminal_id }));
  await call({ ...resize, fence: Number(grant["fence"]) });
  const terminals = arr(obj(await call({ op: "pty_list" }))["terminals"]);
  expect(terminals.find((t) => obj(t)["terminal_id"] === terminal_id)).toMatchObject({ cwd: "/work/test", size: { rows: 40, cols: 120 } });
});

it("round-trips a project's reasoning choice independently of other projects", async () => {
  const call = session();
  await call({ op: "project_jev_reasoning_set", project_id: "a", enabled: true });
  expect(await call({ op: "project_jev_reasoning_get", project_id: "a" })).toMatchObject({ enabled: true });
  expect(await call({ op: "project_jev_reasoning_get", project_id: "b" })).toMatchObject({ enabled: false });
});

it("reflects a decision key's presence and removal in verification", async () => {
  const call = session();
  await expect(call({ op: "decision_key_set", key: " " })).rejects.toMatchObject({ code: "DAEMON.INVALID_PARAMS" });
  await call({ op: "decision_key_set", key: "fixture-only" });
  expect(await call({ op: "decision_key_check" })).toEqual({ present: true, last4: "only" });
  expect(await call({ op: "decision_key_verify" })).toMatchObject({ valid: true });
  await call({ op: "decision_key_clear" });
  expect(await call({ op: "decision_key_verify" })).toMatchObject({ valid: false, status: "missing" });
});

it("connects and disconnects the demo Juice sign-in without a real account", async () => {
  const call = session();
  const off = { connected: false, method: null, sign_in: "idle", sign_in_error: null, sign_in_message: null, store_available: true };
  expect(await call({ op: "connector_juice_status" })).toEqual(off);
  await expect(call({ op: "connector_juice_sign_in_start" })).rejects.toMatchObject({ code: "CONNECTOR.JUICE.SIGN_IN" });
  await expect(call({ op: "connector_juice_key_set", key: "not-a-key" })).rejects.toMatchObject({ code: "CONNECTOR.JUICE.SIGN_IN" });
  expect(await call({ op: "connector_juice_key_set", key: " ms_live_fixture-only " })).toEqual({ ...off, connected: true, method: "api_key" });
  expect(await call({ op: "connector_juice_sign_in_cancel" })).toMatchObject({ connected: true });
  expect(await call({ op: "connector_juice_sign_out" })).toEqual(off);
});

it("reads back each role's own saved account order", async () => {
  const call = session();
  const roles = ["implementer", "reviewer"].map((role) => ({ role, entries: [{ instance_id: role + "-account", model: "fast" }] }));
  await call({ op: "roles_set", roles });
  expect(await call({ op: "routing_order_get", role: "reviewer" })).toMatchObject({ chain: roles[1] });
});

it.each(["quota_probe", "provider_quota_probe"] as const)("returns only the requested account for %s", async (op) => {
  const call = session();
  const [account] = arr(obj(await call({ op: "quota_snapshot" }))["accounts"]).map(obj);
  const instance_id = s(account!["instance_id"]);
  expect(await call({ op, instance_id })).toMatchObject({ account: { instance_id } });
  expect(await call({ op, instance_id: "missing" })).toEqual({ account: null });
});

it("removes a connector's resources when its account is disconnected", async () => {
  const call = session();
  const account_id = "fixture-linear";
  await call({ op: "connector_account_bind", kind: "linear", account_id, secret: "fixture-only" });
  expect(await call({ op: "connector_account_resources", account_id })).toMatchObject({ resources: [{ kind: "linear" }] });
  await call({ op: "connector_sync_run", account_id, resource: "linear" });
  expect(await call({ op: "connector_account_status", account_id })).toMatchObject({ sync: [{ stale: false }] });
  await call({ op: "connector_account_remove", account_id });
  expect(await call({ op: "connector_account_resources", account_id })).toMatchObject({ resources: [] });
});

it("routes a held requirements message and removes a cancelled run from the active list", async () => {
  const call = session();
  const [run] = arr(obj(await call({ op: "requirements_list" }))["runs"]);
  const run_id = s(obj(run)["run_id"]);
  const detail = async () => obj(await call({ op: "requirements_get", run_id }));
  const [held] = arr((await detail())["held_messages"]);
  await call({ op: "requirements_route", run_id, message_id: s(obj(held)["message_id"]), route: "new_request" });
  expect((await detail())["held_messages"]).toEqual([]);
  await call({ op: "requirements_cancel", run_id });
  expect((await detail())["status"]).toBe("cancelled");
  expect(await call({ op: "requirements_resume" })).toMatchObject({ runs: [] });
});

it("removes a cancelled development run from resume but keeps its final status", async () => {
  const call = session();
  const ids = (raw: unknown) => arr(obj(raw)["runs"]).map((r) => s(obj(r)["run_id"]));
  const [first, ...others] = ids(await call({ op: "devruns_list" }));
  await call({ op: "devruns_cancel", run_id: first! });
  expect(ids(await call({ op: "devruns_resume" }))).toEqual(others);
  expect(await call({ op: "devruns_get", run_id: first! })).toMatchObject({ status: "cancelled" });
});

it("puts the demo coding run on a red-edit wait that offers to stop the run", async () => {
  const transport = new DemoTransport({ now: () => 1000, autoplay: false });
  transport.waitOnRedEdit();
  const coding = obj(await transport.request("daemon_call", { op: { op: "devruns_get", run_id: "cod-demo-1" } }));
  expect(coding).toMatchObject({ status: "active", waiting_for_you: true, wait: { reason_code: "red_tests_edited" } });
  expect(arr(obj(coding["wait"])["options"]).map((o) => s(obj(o)["id"]))).toEqual(["restore_red_tests", "approve_red_edit", "abort"]);
});

it("keeps completed Brain runs visible and refuses responses without a pending question", async () => {
  const call = session();
  await call({ op: "brain_configure", tamma_ai_enabled: true });
  await call({ op: "brain_device_register" });
  const { run_id } = await call({ op: "brain_run_start", workflow_id: "feature.v1", title: "Review" }) as { run_id: string };
  expect(await call({ op: "brain_run_cancel", run_id })).toMatchObject({ cancelled: false });
  expect(arr(obj(await call({ op: "brain_run_list" }))["runs"])).toContainEqual(expect.objectContaining({ run_id, status: "completed" }));
  expect(await call({ op: "brain_run_pending", run_id })).toMatchObject({ pending: [] });
  await expect(call({ op: "brain_run_respond", run_id, wait_id: "absent", choice: "answer" })).rejects.toMatchObject({ code: "NOT_FOUND" });
});

it("shows a merged fork under its parent when the thread tree is read again", async () => {
  const call = session();
  const parent_thread_id = "th-claude";
  const fork = obj(await call({ op: "thread_fork", parent_thread_id, task: "Review change", role: "tester" }));
  const thread_id = s(obj(fork["thread"])["thread_id"]);
  await call({ op: "thread_merge_back", thread_id });
  const tree = obj(await call({ op: "thread_tree", thread_id: parent_thread_id }));
  const parent = arr(obj(tree["root"])["children"]).map(obj).find((n) => n["thread_id"] === parent_thread_id);
  expect(parent?.["children"]).toContainEqual(expect.objectContaining({ thread_id, work_state: "completed" }));
});

it("renders the configured tutorial levels and the saved completion response", async () => {
  const call = session();
  const matrix = parseTutorialMatrix(await call({ op: "governance_tutorial_levels" }));
  expect(matrix.actions.length).toBeGreaterThan(0);
  const level = matrix.dial.default;
  const out = obj(await call({ op: "governance_tutorial_complete", version: 1, level, ticks: [] }));
  expect(parseTutorialStatus(out["status"])).toMatchObject({ completed: true, level });
});

it("exposes ordered configuration layers and counts only actionable inbox entries", async () => {
  const call = session();
  const layers = obj(await call({ op: "config_layers" }));
  expect(arr(layers["layers"]).map((l) => obj(l)["layer"])).toEqual(["builtin", "global", "repo", "local"]);
  const inbox = obj(await call({ op: "lawh_inbox" }));
  expect(arr(inbox["items"]).length).toBeGreaterThan(0);
  expect(inbox["actionable"]).toBe(arr(inbox["items"]).filter((i) => obj(i)["inboxState"] === "actionable").length);
});

it("reads the requested document id and reports the offline GitHub CLI status", async () => {
  const transport = new DemoTransport();
  const raw = await transport.request("daemon_call", { op: { op: "document_get", document_id: "plan" } });
  expect(raw).toMatchObject({ envelope: { documentId: "plan", revision: 1 } });
  expect(await transport.request("gh_cli_status", {})).toMatchObject({ available: false, loggedIn: false, login: null });
});

it("delivers a submitted chat to the project timeline with its original command id", async () => {
  const transport = new DemoTransport();
  const state = initialDaemonState();
  await transport.subscribe((event) => { applyBatch(state, [event]); });
  try {
    const project_id = state.activeProjectId!;
    await transport.request("daemon_call", { op: { op: "orc_chat", project_id, command_id: "msg-one", text: "  Review this  " } });
    expect(state.threads[project_id]).toContainEqual(expect.objectContaining({ id: "msg-one", text: "Review this", role: "user" }));
  } finally {
    transport.close();
  }
});

it("issues separate message receipts for two queued thread sends", async () => {
  const call = session();
  const send = () => call({ op: "thread_send", thread_id: "th-claude", text: "Review" }).then(obj);
  const first = await send();
  const second = await send();
  expect(first).toMatchObject({ message_id: expect.any(String), outcome: "queued" });
  expect(second["message_id"]).not.toBe(first["message_id"]);
});

it("lists a started provider turn while its approval is pending", async () => {
  const call = session();
  const started = obj(await call({ op: "provider_turn_start", workflow_id: "run", input: "Review" }));
  const raw = obj(await call({ op: "provider_turn_list" }));
  expect(raw["turns"]).toContainEqual(expect.objectContaining({ turn_id: started["turn_id"] }));
});
