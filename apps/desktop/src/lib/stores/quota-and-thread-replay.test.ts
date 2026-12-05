import { expect, it } from "vitest";
import type { StoredEvent } from "../ipc/types";
import { applyStoredEvents } from "./projection";
import { initialDaemonState, type Effect } from "./reducer";

function replay() {
  const state = initialDaemonState();
  const effects: Effect[] = [];
  let sequence = 0;
  function append(type: string, payload: StoredEvent["payload"], tags: StoredEvent["tags"] = []) {
    const seq = String(++sequence);
    applyStoredEvents(state, [{
      seq, type, payload, tags, event_id: "event-" + seq, schema_version: 1,
      recorded_at: "2026-01-01T00:00:00Z", correlation_id: "thread",
    }], false, effects);
  }
  return { state, effects, append };
}

it.each([
  [null, null, "unknown", null], [null, 95, "critical", 95], [89.9, 1, "warn", 90],
  [94, 100, "warn", 94], [95, 10, "critical", 95], [-5, null, "ok", 0], [101, null, "critical", 100],
])("uses live %s and passive %s for the active account's quota pill", (live, passive, level, sessionPct) => {
  const { state, append } = replay();
  append("PROVIDER.QUOTA.UPDATED", { accountId: "work", status: "active", live: { pct: live }, passive: { pct: passive } });
  expect(state.quota).toMatchObject({ provider: "work", sessionPct, weeklyPct: passive, level });
});

it("preserves the last valid cap and removes subscription attribution on a billing change", () => {
  const { state, append } = replay();
  append("PROVIDER.QUOTA.UPDATED", { accountId: "work", vendor: "Example", billing: "subscription", models: ["small", null], planCap: { used: 7, cap: 20 } });
  expect(state.accounts[0]).toMatchObject({ models: ["small"], planCap: { used: 7, cap: 20, unit: "requests" }, subscriptionCompany: "Example" });
  append("PROVIDER.QUOTA.UPDATED", { accountId: "work", vendor: "Example", billing: "api", planCap: { used: 8, cap: 0 } });
  expect(state.accounts[0]?.subscriptionCompany).toBeUndefined();
  expect(state.accounts[0]?.planCap).toEqual({ used: 7, cap: 20, unit: "requests" });
});

// BUG: exhausting the only active account leaves its earlier healthy quota in the status bar.
it.fails("stops reporting a healthy quota when the active account is exhausted without a replacement", () => {
  const { state, append } = replay();
  append("PROVIDER.QUOTA.UPDATED", { accountId: "work", status: "active", live: { pct: 42 } });
  expect(state.quota).toMatchObject({ sessionPct: 42, level: "ok" });
  append("PROVIDER.QUOTA.EXHAUSTED", { accountId: "work" });
  expect(state.accounts.map(a => a.status)).toEqual(["exhausted"]);
  expect(state.quota.level).not.toBe("ok");
});

it.each(["messageId", "message_id", "steerId", "steer_id"])("replays an agent message identified by %s into its project timeline", key => {
  const { state, append } = replay();
  append("THREAD.MESSAGE.QUEUED", { thread_id: "worker", project_id: "project", sender_kind: "agent",
    sender_thread_id: "lead", sender_thread_title: "Lead", sender_attempt_id: "a1", [key]: "message", body: "Run tests", hop: 2 });
  expect(state.threads["project"]).toMatchObject([{ kind: "message", id: "message", author: "Lead", senderAttemptId: "a1", hop: 2, text: "Run tests" }]);
});

it("joins an unaddressed reply to the oldest unanswered steer on the same child thread", () => {
  const { state, append } = replay();
  for (const id of ["one", "two"]) append("SUBTHREAD.SPAWN.RECORDED", { subThreadId: id, projectId: "project" });
  append("SUBTHREAD.STEER.SUBMITTED", { subThreadId: "one", text: "First" });
  append("SUBTHREAD.STEER.SUBMITTED", { subThreadId: "two", text: "Other" });
  append("SUBTHREAD.STEER.SUBMITTED", { subThreadId: "one", text: "Next" });
  for (const text of ["First reply", "Second reply"]) append("SUBTHREAD.STEER.REPLIED", { subThreadId: "one", text });
  expect(state.threads["project"]).toMatchObject([
    { userText: "First", agentReply: "First reply" }, { userText: "Other", agentReply: "" }, { userText: "Next", agentReply: "Second reply" },
  ]);
});

it("retains failure details through partial updates and clears them when the child recovers", () => {
  const { state, append } = replay();
  append("SUBTHREAD.SPAWN.RECORDED", { subThreadId: "worker", projectId: "project", title: "Original" });
  append("SUBTHREAD.STATUS.CHANGED", { subThreadId: "worker", status: "error", workflowId: "run",
    parent_thread_id: "lead", is_lead: false, failure: { message: "Unavailable" } });
  append("SUBTHREAD.STATUS.CHANGED", { subThreadId: "worker", title: "Retrying" });
  expect(state.subThreads).toMatchObject([{ title: "Retrying", status: "error", workflowId: "run", parentThreadId: "lead", isLead: false, failure: { message: "Unavailable", code: "" } }]);
  append("SUBTHREAD.STATUS.CHANGED", { subThreadId: "worker", status: "running" });
  expect(state.subThreads[0]?.failure).toBeUndefined();
  expect(state.subThreads[0]?.title).toBe("Retrying");
});
