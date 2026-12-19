import { expect, it } from "vitest";
import { DEFAULT_CONFIG } from "../config/studio";
import type { FailoverReason, StoredEvent } from "../ipc/types";
import { demoSnapshot } from "../../test/fixtures/demo-data";
import { applyStoredEvents, PROJECTED_TYPES } from "./projection";
import { applyBatch, initialDaemonState, type Effect } from "./reducer";

function replay() {
  const state = initialDaemonState();
  const effects: Effect[] = [];
  let seq = 0;
  function emit(type: StoredEvent["type"], payload: Record<string, unknown>) {
    const id = String(++seq);
    applyStoredEvents(state, [{ type, payload, event_id: id, seq: id, correlation_id: "test",
      tags: [{ key: "projectId", value: "work" }], schema_version: 1, recorded_at: "2026-01-01T00:00:00Z" }], false, effects);
  }
  return { state, effects, emit };
}

it.each(PROJECTED_TYPES.filter((t) => t.startsWith("REQUIREMENTS.") || t.startsWith("DEVRUN.")))(
  "%s requests a fresh read for the tagged project", (type) => {
    const { emit, effects } = replay();
    emit(type, {});
    const family = type.startsWith("REQUIREMENTS.") ? "requirements" : "devruns";
    expect(effects).toContainEqual({ type: family + ".refresh", projectId: "work" });
  },
);

const peers = {
  "ORC.PEER.APPROVAL_REQUIRED": "pending_approval", "ORC.PEER.QUEUED": "queued_offline", "ORC.PEER.SENT": "sent",
  "ORC.PEER.RECEIVED": "acked", "ORC.PEER.REPLIED": "replied", "ORC.PEER.TIMED_OUT": "timed_out", "ORC.PEER.REJECTED": "rejected",
} satisfies Record<Extract<(typeof PROJECTED_TYPES)[number], `ORC.PEER.${string}`>, string>;
it.each(Object.entries(peers))("%s preserves the message identity for subsequent hydration", (type, status) => {
  const { emit, state } = replay();
  emit(type, { fromProjectId: "from", toProjectId: "to", messageId: "one" });
  const direction = type === "ORC.PEER.RECEIVED" ? "inbound" : "outbound";
  expect(state.threads["work"]).toMatchObject([{ id: "peer-" + direction + "-one", status, direction, messageId: "one" }]);
});

const tools = {
  "ORC.TOOL.COMPLETED": "Tamma completed an action", "ORC.TOOL.APPROVAL_REQUIRED": "Needs your OK",
  "ORC.TOOL.DENIED": "Action blocked by your settings", "ORC.TOOL.FAILED": "Tamma could not complete the action",
} satisfies Record<Extract<(typeof PROJECTED_TYPES)[number], `ORC.TOOL.${string}`>, string>;
it.each(Object.entries(tools))("%s gives the activity card the corresponding outcome", (type, label) => {
  const { emit, state } = replay();
  emit(type, { projectId: "work" });
  expect(state.threads["work"]).toMatchObject([{ kind: "activity", label }]);
});

// A benchmark showed "Tamma could not complete the action" with nothing to act on when the
// Orchestrator's start request was refused. The card now says what it means in plain words, and
// never the refusal's raw text.
it("a start refused for its argument shape says in plain words that nothing started", () => {
  const { emit, state } = replay();
  emit("ORC.TOOL.FAILED", { projectId: "work", tool: "workflow.start", code: "ORC.START.BAD_ARGUMENTS",
    reason: "`context.work_state` has the wrong type.", refusedArgs: [] });
  const [card] = state.threads["work"] ?? [];
  expect(card).toMatchObject({ kind: "activity", label: "The work did not start" });
  expect(card).toMatchObject({ details: [expect.stringContaining("nothing has changed")] });
  expect(JSON.stringify(card)).not.toContain("work_state");
});

it("a start with no project folder asks the person to choose one, not the shape card", () => {
  const { emit, state } = replay();
  emit("ORC.TOOL.FAILED", { projectId: "work", tool: "workflow.start", code: "ORC.START.NO_FOLDER",
    reason: "Choose a project folder before starting this work.", refusedArgs: [] });
  const [card] = state.threads["work"] ?? [];
  expect(card).toMatchObject({ kind: "activity", label: "Choose a project folder to start this work" });
  expect(JSON.stringify(card)).not.toContain("The work did not start");
});

// #529: a start Tamma did not make because the chat's requirements run is still open is not a
// settings block, and says so.
it("a start refused while the requirements run is open says no second flow started", () => {
  const { emit, state } = replay();
  emit("ORC.TOOL.DENIED", { projectId: "work", tool: "workflow.start", code: "WORKFLOW.START.REQUIREMENTS_OPEN" });
  const [card] = state.threads["work"] ?? [];
  expect(card).toMatchObject({ kind: "activity", label: "No second flow started" });
  expect(card).toMatchObject({ details: [expect.stringContaining("requirements run is still open")] });
  expect(JSON.stringify(card)).not.toContain("blocked by your settings");
});

it("a code that names an object property is not a start card", () => {
  const { emit, state } = replay();
  emit("ORC.TOOL.FAILED", { projectId: "work", tool: "workflow.start", code: "constructor", refusedArgs: [] });
  expect(state.threads["work"]).toMatchObject([{ kind: "activity", label: "Tamma could not complete the action", details: [] }]);
});

it("any other failed start keeps the general card", () => {
  const { emit, state } = replay();
  emit("ORC.TOOL.FAILED", { projectId: "work", tool: "workflow.start", reason: "engine error", refusedArgs: [] });
  expect(state.threads["work"]).toMatchObject([{ kind: "activity", label: "Tamma could not complete the action", details: [] }]);
});

it("uses the synced task title in the focus divider and clears selection when the project is removed", () => {
  const { emit, state } = replay();
  emit("PROJECT.REGISTRATION.RECORDED", { projectId: "work", name: "Work" });
  emit("TASK.ISSUE.SYNCED", { taskId: "T1", title: "Fix sync", projectId: "work" });
  emit("ORC.FOCUS.REQUESTED", { projectId: "work", taskId: "T1" });
  expect(state.threads["work"]).toMatchObject([{ taskId: "T1", label: "Task · T1 Fix sync" }]);
  state.activeProjectId = "work";
  emit("PROJECT.REGISTRATION.REMOVED", { projectId: "work" });
  expect(state.activeProjectId).toBeNull();
});

it("tracks a new review, replaces its previous version, and keeps plan and diff identities separate", () => {
  const { emit, state } = replay();
  const payload = { projectId: "work", workflow_id: "run" };
  emit("DOCUMENT.REVIEW.RECORDED", payload);
  emit("DOCUMENT.PRODUCE.RECORDED", { ...payload, document_type: "plan" });
  emit("DOCUMENT.PRODUCE.RECORDED", { ...payload, document_type: "review" });
  expect(state.threads["work"]).toMatchObject([
    { kind: "review", reviewKind: "plan", version: "2" }, { kind: "review", reviewKind: "diff", version: "3" },
  ]);
});

it("routes preview and device attention to the pane holding the new state", () => {
  const { state, effects, emit } = replay();
  emit("PREVIEW.SERVER.STARTED", { url: "http://localhost:4321", port: 4321 });
  emit("SIMULATOR.DEVICE.BOOTED", { name: "Test phone", platform: "ios" });
  expect(state.preview).toMatchObject({ port: 4321, status: "ready" });
  expect(state.simulator).toMatchObject({ name: "Test phone", status: "booted" });
  expect(effects).toEqual([{ type: "attention", tab: "browser" }, { type: "attention", tab: "simulator" }]);
});

it("applies only global config changes and leaves a proposal pending for a separate decision", () => {
  const { state, emit } = replay();
  const config = { ...DEFAULT_CONFIG, autonomy: 33 };
  emit("CONFIG.CHANGE.APPLIED", { generation: 2, projectKey: "global", config });
  emit("CONFIG.CHANGE.APPLIED", { generation: 3, projectKey: "work", config: DEFAULT_CONFIG });
  emit("CONFIG.PROPOSAL.PUBLISHED", { proposalId: "p", config: DEFAULT_CONFIG, changes: [{ path: "autonomy", before: 33, after: DEFAULT_CONFIG.autonomy }] });
  expect(state.config.autonomy).toBe(33);
  expect(state.proposals).toMatchObject([{ id: "p", status: "pending", changes: [{ before: "33", after: String(DEFAULT_CONFIG.autonomy) }] }]);
});

it("preserves the checkpoint's identity during restore and the merge base per project", () => {
  const { state, emit } = replay();
  emit("CHECKPOINT.CAPTURE.SUCCEEDED", { checkpoint_id: "cp", worktree_id: "tree" });
  emit("CHECKPOINT.RESTORE.SUCCEEDED", { checkpoint_id: "cp" });
  emit("WORKFLOW.EFFECT.COMPLETED", { project_id: "work", local_merge_base: "base" });
  expect(state.checkpoints).toMatchObject([{ id: "cp", worktreeId: "tree", state: "restored" }]);
  expect(state.localMergeBases["work"]).toBe("base");
});

it.each([
  [true, false, "done"], [false, true, "done"], [false, false, "error"],
] as const)("projects visual verification passed=%s skipped=%s as %s", (passed, skipped, status) => {
  const { state, emit } = replay();
  emit("WORKFLOW.VISUAL_VERIFY.COMPLETED", { workflow_id: "run", project_id: "work", passed, skipped, summary: "Screen result" });
  expect(state.subThreads).toMatchObject([{ workflowId: "run", status }]);
});

const failovers = { preemptive: "failover", exhausted: "failover", manual: "provider_switch", recovered: "provider_switch", error: "failover", restrictions_unenforced: "failover" } satisfies Record<FailoverReason, string>;

it.each(Object.keys(failovers) as FailoverReason[])("preserves %s in the timeline and announcement", (reason) => {
  const { state, emit } = replay();
  const seed = demoSnapshot(1000);
  applyBatch(state, [{ kind: "snapshot", snapshot: seed }]);
  const [from, to] = state.accounts;
  emit("PROVIDER.FAILOVER.SWITCHED", { from: from!.id, to: to!.id, kind: reason, task: "specific-task" });
  const entry = state.failover.find((f) => f.task === "specific-task")!;
  expect(entry.reason).toBe(reason);
  expect(state.accounts.find((a) => a.id === to!.id)?.status).toBe("active");
  const effects = applyBatch(state, [{ kind: "failover", entry }]);
  expect(effects).toContainEqual(expect.objectContaining({ type: "announce", family: failovers[reason] }));
});

it("projects agent delivery, steering and acknowledgements onto the same message", () => {
  const { state, emit } = replay();
  const subThread = { id: "sub", projectId: "work", agent: "qa", title: "QA", status: "running" } as const;
  const incoming = { threadId: "sub", projectId: "work", senderKind: "agent", text: "Initial", at: 1 } as const;
  applyBatch(state, [
    { kind: "subthread.upsert", subThread },
    { kind: "thread.message.queued", ...incoming, messageId: "m" },
    { kind: "thread.steer.applied", ...incoming, steerId: "m", text: "Updated" },
    { kind: "thread.agent_message.sent", fromThreadId: "sender", toThreadId: "sub", messageId: "m", mode: "steer", outcome: "queued" },
  ]);
  expect(state.subThreads[0]?.lines).toMatchObject([{ id: "m", text: "Updated" }]);
  expect(state.threads["sender"]).toMatchObject([{ kind: "agent_sent", messageId: "m" }]);
  emit("THREAD.MESSAGE.DELIVERED", { messageId: "m" });
  expect(state.steerReceipts["m"]).toEqual({});
  emit("SUBTHREAD.OUTPUT.APPENDED", { subThreadId: "sub", who: "tool", text: "Output" });
  emit("SUBTHREAD.STEER.REPLIED", { subThreadId: "sub", text: "Reply" });
  expect(state.subThreads[0]?.lines.slice(1)).toMatchObject([{ who: "tool", text: "Output" }, { who: "agent", text: "Reply" }]);
});

it("finishes the named wait when two waits share a target", () => {
  const state = initialDaemonState();
  const pair = { fromThreadId: "owner", targetThreadId: "reviewer" };
  applyBatch(state, [
    { kind: "thread.agent_wait.started", ...pair, id: "first", at: 1 },
    { kind: "thread.agent_wait.started", ...pair, id: "next", at: 2 },
    { kind: "thread.agent_wait.finished", ...pair, id: "first", timedOut: false, at: 3 },
  ]);
  expect(state.threads["owner"]).toMatchObject([{ id: "first", status: "finished" }, { id: "next", status: "waiting" }]);
});

it("updates account, quota, configuration and task consumers from a native batch", () => {
  const state = initialDaemonState();
  const snapshot = demoSnapshot(1234);
  const account = snapshot.accounts[0]!;
  const task = snapshot.tasks[0]!;
  const diff = snapshot.diffs[0]!;
  const config = { ...DEFAULT_CONFIG, autonomy: 47 };
  const proposal = { id: "p", prompt: "", summary: "Dial", changes: [], config, notUnderstood: [], status: "pending", at: 1 } as const;
  const effects = applyBatch(state, [
    { kind: "snapshot", snapshot }, { kind: "account.upsert", account: { ...account, account: "renamed" } },
    { kind: "quota", quota: { ...snapshot.quota, sessionPct: 72 } }, { kind: "autonomy", value: 47 },
    { kind: "config.proposal", proposal: { ...proposal, changes: [], notUnderstood: [] } }, { kind: "config", config },
    { kind: "task.upsert", task: { ...task, title: "Latest" } }, { kind: "diff", diff }, { kind: "shell.thread", id: "sub" },
  ]);
  expect(state.accounts.find((a) => a.id === account.id)?.account).toBe("renamed");
  expect(state.quota.sessionPct).toBe(72);
  expect(state.autonomy).toBe(47);
  expect(state.proposals[0]?.config.autonomy).toBe(state.config.autonomy);
  expect(state.tasks.find((t) => t.id === task.id)?.title).toBe("Latest");
  expect(state.diffs.filter((d) => d.id === diff.id)).toHaveLength(1);
  expect(effects).toContainEqual({ type: "attention", tab: "diff" });
  expect(effects).toContainEqual({ type: "thread", id: "sub" });
});

it("expires the requested pairing and re-reads the device list after an invitation", () => {
  const { emit, state } = replay();
  emit("DEVICE.PAIRING.REQUESTED", { requestId: "a", deviceId: "phone-a" });
  emit("DEVICE.PAIRING.REQUESTED", { requestId: "b", deviceId: "phone-b" });
  emit("DEVICE.PAIRING.EXPIRED", { requestId: "a" });
  expect(state.pendingPairings).toMatchObject([{ requestId: "b" }]);
  const version = state.deviceSyncVersion;
  emit("REMOTE.INVITATION.CREATED", {});
  expect(state.deviceSyncVersion).toBe(version + 1);
});
