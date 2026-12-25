import { expect, it } from "vitest";
import type { StoredEvent } from "../ipc/types";
import { presetConfig } from "../config/studio";
import { projectStoredEvent } from "./projection";
import { initialDaemonState, type Effect } from "./reducer";

function replay() {
  const state = initialDaemonState();
  const effects: Effect[] = [];
  let seq = 0;
  function append(type: string, payload: Record<string, unknown>, id?: string) {
    seq++;
    const event: StoredEvent = {
      type, payload, event_id: id ?? String(seq), seq: String(seq), tags: [], schema_version: 1,
      correlation_id: "replay", recorded_at: "2026-01-01T00:00:00Z",
    };
    projectStoredEvent(state, event, effects);
  }
  return { state, effects, append };
}

// The stored-event envelope accepts payloads from older daemons. A partial event must
// neither overwrite existing data nor schedule attention, hydration or a user notice.
it.each([
  ["PROJECT.REGISTRATION.RECORDED", { name: "Other" }],
  ["PROJECT.COMPLETION.FLAGGED", { projectId: "docs" }],
  ["PROJECT.JEV_REASONING.CHANGED", {}],
  ["REPO.HYGIENE.RECORDED", {}],
  ["REPO.COMMIT_PUSH.RECORDED", {}],
  ["DOCUMENT.REVIEW.RECORDED", { projectId: "docs" }],
  ["DOCUMENT.REVIEW.RECORDED", { workflow_id: "unmapped" }],
  ["DOCUMENT.PRODUCE.RECORDED", { projectId: "docs", workflow_id: "run", document_type: "notes" }],
  ["DOCUMENT.PRODUCE.RECORDED", { projectId: "docs", workflow_id: "run", document_type: "plan" }],
  ["ORC.TOOL.APPROVAL_REQUIRED", { proposalId: "p" }],
  ["ORC.TRIGGER.RECEIVED", { kind: "wake" }],
  ["ORC.MESSAGE.APPENDED", { text: "Unaddressed" }],
  ["ORC.MESSAGE.SUBMITTED", { projectId: "docs" }],
  ["ORC.PEER.RECEIVED", { projectId: "docs" }],
  ["ORC.PEER.SENT", { messageId: "m" }],
  ["ORC.FOCUS.REQUESTED", { projectId: "docs" }],
  ["SUBTHREAD.SPAWN.RECORDED", { projectId: "docs" }],
  ["SUBTHREAD.OUTPUT.APPENDED", { subThreadId: "missing", text: "late" }],
  ["THREAD.MESSAGE.QUEUED", { text: "Unaddressed" }],
  ["THREAD.AGENT_MESSAGE.SENT", { fromThreadId: "from" }],
  ["THREAD.AGENT_WAIT.STARTED", { fromThreadId: "from" }],
  ["THREAD.AGENT_WAIT.FINISHED", { targetThreadId: "to" }],
  ["PROVIDER.QUOTA.UPDATED", { status: "active" }],
  ["PROVIDER.QUOTA.EXHAUSTED", { to: "other" }],
  ["PROVIDER.QUOTA.RECOVERED", { switchedFrom: "other" }],
  ["PROVIDER.FAILOVER.SWITCHED", { from: "docs" }],
  ["PROVIDER.LIMIT.NOTICE", { notice: "out" }],
  ["LAWH.DECISION.PUBLISHED", { decisionId: "d", projectId: "docs" }],
  ["READING_ROOM.DECISION.REVISED", { title: "Updated" }],
  ["READING_ROOM.ANSWER.RECORDED", { optionId: "yes" }],
  ["READING_ROOM.DECISION.SETTLED", { decisionId: "unknown" }],
  ["TASK.ISSUE.SYNCED", { taskId: "work" }],
  ["PREVIEW.SERVER.STARTED", { url: "http://localhost" }],
  ["SIMULATOR.DEVICE.BOOTED", { name: "phone", platform: "unknown" }],
  ["PROVIDER_RUN.FINISH.SUCCEEDED", { usage: { input_tokens: 5 } }],
  ["DEVICE.PAIRING.REQUESTED", { requestId: "r" }],
  ["DEVICE.PAIRING.APPROVED", { requestId: "r" }],
  ["DEVICE.PAIRING.EXPIRED", {}],
  ["DEVICE.SESSION.STARTED", {}],
  ["DEVICE.ACCESS.REVOKED", {}],
  ["DEVICE.ACCESS.RESTORED", {}],
  ["DECISION.EVALUATE.COMPLETED", { answers: {} }],
] satisfies [string, Record<string, unknown>][])("preserves desktop state when %s lacks a usable address or value", (type, payload) => {
  const { state, append, effects } = replay();
  append("PROJECT.REGISTRATION.RECORDED", { projectId: "docs", registered: true, name: "Documentation" });
  append("ORC.MESSAGE.APPENDED", { projectId: "docs", text: "Keep this conversation" });
  const before = structuredClone(state);
  append(type, payload);
  expect(state).toEqual(before);
  expect(effects).toEqual([]);
});

it("uses the next available project when removing the current selection, then clears the final selection", () => {
  const { state, append } = replay();
  append("PROJECT.REGISTRATION.RECORDED", { projectId: "guide", repo_path: "/fixtures/guide" });
  append("PROJECT.REGISTRATION.RECORDED", { projectId: "docs" });
  expect(state.projects[0]?.repoPath).toBe("/fixtures/guide");
  state.activeProjectId = "guide";
  append("PROJECT.REGISTRATION.REMOVED", { projectId: "guide" });
  expect(state.activeProjectId).toBe("docs");
  append("PROJECT.REGISTRATION.REMOVED", { projectId: "docs" });
  expect(state.activeProjectId).toBeNull();
  expect(state.projects).toEqual([]);
});

it("keeps one actionable start proposal when a newer permission request supersedes it", () => {
  const { state, append } = replay();
  for (const proposalId of ["first", "second"]) append("ORC.TOOL.APPROVAL_REQUIRED", { projectId: "docs", proposalId });
  expect(state.threads["docs"]).toMatchObject([
    { id: "first", proposalId: null, label: "Superseded by a newer proposal" },
    { id: "second", proposalId: "second", label: "Ready to start" },
  ]);
});

it("keeps a waiting start card when Tamma proposes or starts other work by itself", () => {
  const { state, append } = replay();
  append("ORC.TOOL.APPROVAL_REQUIRED", { projectId: "docs", proposalId: "first" });
  append("ORC.TOOL.APPROVAL_REQUIRED", { projectId: "docs", proposalId: "second", keepsCards: true });
  append("ORC.TOOL.COMPLETED", { projectId: "docs", tool: "workflow.start", workflowId: "wf-3", keepsCards: true });
  const cards = state.threads["docs"]!.filter((i) => i.kind === "activity" && i.proposalId);
  expect(cards).toMatchObject([
    { id: "first", proposalId: "first", label: "Ready to start" },
    { id: "second", proposalId: "second", label: "Ready to start" },
  ]);
});

it("bounds switch history across redelivery and switches involving accounts absent from the snapshot", () => {
  const { state, append } = replay();
  for (let n = 1; n <= 201; n++) {
    append("PROVIDER.FAILOVER.SWITCHED", { from: "previous", to: "next" }, String(n));
  }
  append("PROVIDER.FAILOVER.SWITCHED", { from: "previous", to: "next" }, "201");
  expect(state.failover.map(row => row.id)).toEqual(Array.from({ length: 200 }, (_, i) => String(i + 2)));
  expect(state.failover.at(-1)).toMatchObject({ from: "previous", to: "next", reason: "manual", task: "" });
  expect(state.accounts).toEqual([]);
});

it("loads old task rankings and ignores malformed configuration that follows a valid global revision", () => {
  const { state, append } = replay();
  const config = presetConfig("multi-sub");
  const apply = (value: unknown) => append("CONFIG.CHANGE.APPLIED", { projectKey: "global", generation: 2, config: value });
  apply({ ...config, tasks: { planning: ["test/plan"], coding: ["test/code"] } });
  expect(state.config.tasks).toMatchObject({ research: ["test/plan"], clarity: ["test/plan"], chat: ["test/plan"], debug: ["test/code"] });
  const saved = structuredClone(state.config);
  for (const value of [null, {}, { ...config, tasks: null }, { ...config, roles: null }, { ...config, autonomy: -4 }]) {
    apply(value);
    expect(state.config).toEqual(saved);
  }
});
