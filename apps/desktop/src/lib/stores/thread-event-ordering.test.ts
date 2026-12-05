import { expect, it } from "vitest";
import { demoSnapshot } from "../../test/fixtures/demo-data";
import { DaemonStore } from "./daemon.svelte";
import { applyBatch } from "./reducer";

it("announces escalation once and clears a decided item from the pending inbox", () => {
  const store = new DaemonStore();
  const decision = { ...demoSnapshot().decisions[0]!, severity: "always_escalate" } as const;
  const publish = { kind: "lawh.decision", decision } as const;
  expect(applyBatch(store.state, [publish])).toEqual([{ type: "attention", tab: "lawh" },
    { type: "announce", family: "escalation", params: { title: decision.title, state: "pending" } }]);
  expect(applyBatch(store.state, [publish])).toEqual([{ type: "attention", tab: "lawh" }]);
  expect(store.pendingDecisions.map(row => row.id)).toEqual([decision.id]);
  expect(applyBatch(store.state, [{ ...publish, decision: { ...decision, status: "decided" } }])).toEqual([]);
  expect(store.pendingDecisions).toHaveLength(0);
});

it("preserves the current autonomy level when an older policy change is redelivered", () => {
  const store = new DaemonStore();
  const change = { id: "first", at: 1, old: 50, new: 75, surface: "welcome", actor: "you" } as const;
  const first = { kind: "policy.changed", change } as const;
  applyBatch(store.state, [first, { ...first, change: { ...change, id: "later", at: 2, old: 75, new: 80 } }]);
  expect(applyBatch(store.state, [first])).toEqual([]);
  expect(store.state.autonomy).toBe(80);
  expect(store.state.policyHistory.map(row => row.new)).toEqual([75, 80]);
});

it("matches unkeyed wait completions to the newest pending wait on the same target", () => {
  const store = new DaemonStore();
  store.state.activeProjectId = "docs";
  const fromThreadId = "docs";
  const targetThreadId = "review";
  const start = { kind: "thread.agent_wait.started", fromThreadId, targetThreadId } as const;
  const finish = { kind: "thread.agent_wait.finished", fromThreadId, targetThreadId, timedOut: false } as const;
  applyBatch(store.state, [start, { ...start, id: "second" }, { ...start, targetThreadId: "other" },
    { kind: "orc.item", projectId: "docs", item: { kind: "message", role: "user", author: "you", id: "m", text: "Update?", at: 10, streaming: false } },
    finish, { ...finish, timedOut: true }]);
  const waits = store.activeThread.filter(row => row.kind === "agent_wait");
  expect(waits.map(row => [row.targetThreadId, row.status])).toEqual([["review", "timed_out"], ["review", "finished"], ["other", "waiting"]]);
  applyBatch(store.state, [{ ...finish, targetThreadId: "unseen", timedOut: true, at: 51 }]);
  expect(store.activeThread.at(-1)).toMatchObject({ id: "agent-wait-docs-unseen-51", status: "timed_out", targetThreadTitle: null });
});

it("keeps agent messages addressed only to a subthread out of the project timeline", () => {
  const store = new DaemonStore();
  store.state.activeProjectId = "docs";
  const subThread = { id: "qa", projectId: "docs", title: "Checks", agent: "tester", status: "running" } as const;
  applyBatch(store.state, [{ kind: "subthread.upsert", subThread },
    { kind: "thread.message.queued", threadId: "qa", messageId: "user" },
    { kind: "thread.steer.applied", threadId: "qa", steerId: "manual" },
    { kind: "thread.message.queued", threadId: "qa", messageId: "empty", senderKind: "agent" },
    { kind: "thread.steer.applied", threadId: "qa", steerId: "steer", text: "Check the guide", senderKind: "agent" }]);
  expect(store.activeSubThreads[0]?.lines).toMatchObject([{ id: "steer", text: "Check the guide" }]);
  expect(store.state.unreadAgentMessages).toEqual({ qa: ["empty", "steer"] });
  expect(store.activeThread).toEqual([]);
});

it("keeps partial stream events from fabricating a message or a subthread during reconnect", () => {
  const store = new DaemonStore();
  store.state.activeProjectId = "docs";
  const item = { kind: "message", role: "orc", author: "orchestrator", text: "Keep this", id: "keep", at: 10, streaming: false } as const;
  applyBatch(store.state, [{ kind: "orc.item", projectId: "docs", item },
    { kind: "orc.delta", projectId: "docs", itemId: "removed", text: "late", done: true },
    { kind: "subthread.line", subThreadId: "removed", line: { id: "late", at: 15, who: "agent", text: "late" } }]);
  expect(store.activeThread).toEqual([item]);
  expect(store.activeSubThreads).toEqual([]);
});
