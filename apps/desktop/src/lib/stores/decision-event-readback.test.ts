import { expect, it, vi } from "vitest";
import { DaemonStore } from "./daemon.svelte";
import { projectStoredEvent } from "./projection";
import type { Effect } from "./reducer";

function inbox() {
  const store = new DaemonStore();
  const effects: Effect[] = [];
  let seq = 0;
  const append = (type: string, payload: Record<string, unknown>) => {
    seq++;
    projectStoredEvent(store.state, { type, payload, seq: String(seq), event_id: "event-" + seq, recorded_at: "2026-01-01T00:00:00Z",
      correlation_id: "", schema_version: 1, tags: [] }, effects);
  };
  const publish = (id: string, extra: Record<string, unknown> = {}) => append("LAWH.DECISION.PUBLISHED", {
    decisionId: id, projectId: "docs", title: "Review", options: [{ id: "yes", label: "Proceed" }, { id: "no", label: "Pause" }], ...extra,
  });
  return { store, effects, append, publish };
}

it.each(["open", "stale", "withdrawn", "answered"])("applies the %s revision to an already settled decision", status => {
  const { store, append, publish, effects } = inbox();
  publish("choice");
  append("READING_ROOM.DECISION.SETTLED", { decisionId: "choice", optionId: "yes", revision: 2 });
  append("READING_ROOM.DECISION.REVISED", { decisionId: "choice", revision: 3, status });
  const pending = status === "open" || status === "stale";
  expect(store.state.decisions[0]).toMatchObject({ revision: 3, lawhStatus: status, status: pending ? "pending" : "decided", lockedOption: pending ? null : "yes" });
  expect(store.pendingDecisions).toHaveLength(pending ? 1 : 0);
  expect(effects.at(-1)).toEqual({ type: "lawh.refresh" });
});

it.each([
  ["READING_ROOM.ANSWER.RECORDED", {}], ["READING_ROOM.DECISION.SETTLED", { optionId: "yes" }], ["READING_ROOM.DECISION.REVISED", { revision: 3 }],
] as const)("requests hydration when %s arrives before the card", (type, extra) => {
  const { store, append, effects } = inbox();
  append(type, { decisionId: "unknown", ...extra });
  expect(effects).toEqual([{ type: "lawh.refresh" }]);
  expect(store.state.decisions).toEqual([]);
});

it("retains the last quorum, tally and revision when an older answer omits them", () => {
  const { store, append, publish } = inbox();
  publish("review");
  append("READING_ROOM.ANSWER.RECORDED", { decisionId: "review", revision: 3, seq: 6, threshold: 2, votes: { yes: 1, no: -1 } });
  append("READING_ROOM.ANSWER.RECORDED", { decisionId: "review" });
  append("READING_ROOM.DECISION.SETTLED", { decisionId: "review", optionId: "retired" });
  expect(store.pendingDecisions).toMatchObject([{ revision: 3, answerSeq: 6, quorum: 2, lockedOption: null,
    options: [{ id: "yes", votes: 1 }, { id: "no", votes: 0 }] }]);
});

it("retains the confirmed push review details when a later published event omits its subject", async () => {
  const { store, publish } = inbox();
  vi.spyOn(store, "request").mockResolvedValue({ tasks: [{ task_id: "task-push", project_id: "docs", kind: "acceptance",
    subject: { kind: "git-commit-push", id: "hooks", commit: false, hook_files: ["notes.txt"], hook_level: 3,
      hook_commands: { commands: [{ hook: "pre-commit", command: "check", level: 3 }], opaque: [] } } }] });
  await store.refreshTasks();
  publish("task-push");
  expect(store.pendingDecisions).toMatchObject([{ id: "task-push", taskKind: "acceptance", subjectKind: "git-commit-push",
    hookFiles: ["notes.txt"], hookLevel: 3, hookCommands: [{ hook: "pre-commit", command: "check", level: 3 }],
    hookOpaque: 0, commitPush: true, commitPushOnly: true, commitPushHooks: true }]);
});

it("requires explicit confirmation for an unfinished task and keeps only valid options", () => {
  const { store, publish } = inbox();
  const options = [null, { id: "accept", label: "Accept", detail: "Ship as-is" }, { id: "retry", label: "Retry", recommended: true }];
  publish("task-1", { subject: { kind: "not_done" }, options });
  expect(store.pendingDecisions[0]?.options.map(o => o.id)).toEqual(["retry"]);
  publish("task-1", { subject: { kind: "not_done", needs_confirmation: true }, options });
  expect(store.pendingDecisions[0]?.options).toMatchObject([{ id: "accept", label: "Accept", detail: "Ship as-is" }, { id: "retry", recommended: true }]);
  publish("task-2", {
    subject: { kind: "not_done", accept_as_is: true },
    options: [
      { id: "request_revision", label: "Check again", recommended: false },
      { id: "accept", label: "Accept as is", recommended: false },
      { id: "reject", label: "Stop run", recommended: false },
    ],
  });
  expect(store.pendingDecisions.find((d) => d.id === "task-2")?.options.map((o) => o.label)).toEqual([
    "Check again",
    "Accept as is",
    "Stop run",
  ]);
});

it("preserves the withdrawal and pending count if a cancelled gate is published again", () => {
  const { store, append, publish, effects } = inbox();
  publish("task-review", { subject: { kind: "repo-hygiene" } });
  publish("task-other");
  append("TASK.GATE.CANCELLED", { task_id: "task-review" });
  effects.length = 0;
  publish("task-review");
  expect(store.state.decisions.find(d => d.id === "task-review")).toMatchObject({ repoHygiene: true, status: "decided", lawhStatus: "withdrawn" });
  expect(store.pendingDecisions.map(d => d.id)).toEqual(["task-other"]);
  expect(store.state.projects[0]?.pendingDecisions).toBe(1);
  expect(effects).toEqual([]);
});

it("shows the options a step that ran out of repairs was published with, approval only for a kept draft", async () => {
  const { store, publish } = inbox();
  const exhausted = (id: string, canAccept: boolean) => publish(id, {
    taskKind: "escalation", source: "task", escalated: true, title: "TestSpec needs your input",
    subject: { kind: "lifecycle", evidence: { can_accept: canAccept } },
    options: [
      ...(canAccept ? [{ id: "accept", label: "Approve and continue", votes: 0, recommended: false }] : []),
      { id: "request_revision", label: "Request revision", votes: 0, recommended: true },
      { id: "reject", label: "Reject", votes: 0, recommended: false },
    ],
  });
  exhausted("kept", true);
  exhausted("malformed", false);
  const labels = (id: string) => store.state.decisions.find(d => d.id === id)!.options.map(o => o.label);
  expect(labels("kept")).toEqual(["Approve and continue", "Request revision", "Reject"]);
  expect(labels("malformed")).toEqual(["Request revision", "Reject"]);
  // Reopening the inbox keeps them: the card for the malformed draft gets no approval back.
  vi.spyOn(store, "request").mockResolvedValue({ tasks: ["kept", "malformed"].map(id => ({
    task_id: id, project_id: "docs", kind: "escalation", reason: "ValidationExhausted", state: "pending",
    subject: { kind: "lifecycle", evidence: { can_accept: id === "kept" } },
  })) });
  await store.refreshTasks();
  expect(labels("kept")).toEqual(["Approve and continue", "Request revision", "Reject"]);
  expect(labels("malformed")).toEqual(["Request revision", "Reject"]);
});
