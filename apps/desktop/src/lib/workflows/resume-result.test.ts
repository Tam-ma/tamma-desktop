import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TransportError } from "../ipc/transport";
import { daemon } from "../stores/daemon.svelte";
import { initialDaemonState } from "../stores/reducer";
import { resumeEscalatedRun } from "./resume";

const target = { kind: "local", decisionId: "task-paused", optionId: "request_revision",
  notes: "Retry the parser stage", idempotencyKey: "retry-1" } as const;
beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.decisions.push({ id: target.decisionId, title: "Review", projectId: "p", summary: "", url: "",
    status: "pending", severity: "normal", at: 0, source: "task", taskRevision: 2, options: [], myVote: null, lockedOption: null });
});
afterEach(() => vi.restoreAllMocks());

it.each([
  ["DAEMON.CLOSED", "unknown"], ["DAEMON.TIMEOUT", "unknown"], ["DAEMON.IO", "unknown"],
  ["TASK.INVALID_OPTION", "denied"], ["DAEMON.CONFLICT", "conflict"],
])("retains the open decision and retry identity on %s", async (code, state) => {
  const request = vi.spyOn(daemon, "request").mockRejectedValueOnce(new TransportError(code, "Try again"))
    .mockResolvedValue({ task: { task_id: target.decisionId, project_id: "p", kind: "escalation", state: "resolved", revision: 3,
      response: { decision: "request_revision", feedback: target.notes } } });
  expect(await resumeEscalatedRun(target)).toEqual({ supported: true, state, code, reason: "Try again" });
  expect(daemon.pendingDecisions.map(d => d.id)).toEqual([target.decisionId]);
  expect(await resumeEscalatedRun(target)).toMatchObject({ supported: true, state: "committed", settled: true });
  expect(daemon.pendingDecisions).toHaveLength(0);
  const writes = request.mock.calls.filter(([, args]) => (args as { op: { op: string } }).op.op === "task_respond");
  const expected = ["daemon_call", { op: { op: "task_respond", task_id: "task-paused", expected_revision: 2,
    response: "request_revision", command_id: "retry-1", feedback: "Retry the parser stage" } }];
  expect(writes).toEqual([expected, expected]);
});
