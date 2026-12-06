import { expect, it } from "vitest";
import type { StoredEvent } from "../ipc/types";
import { applyStoredEvents, PROJECTED_TYPES } from "./projection";
import { initialDaemonState, type Effect } from "./reducer";

function timeline() {
  const state = initialDaemonState();
  const effects: Effect[] = [];
  let sequence = 0;
  function append(type: typeof PROJECTED_TYPES[number], payload: StoredEvent["payload"], tags: Record<string, string> = {}) {
    const seq = String(++sequence);
    applyStoredEvents(state, [{ seq, type, payload, tags: Object.entries(tags).map(([key, value]) => ({ key, value })),
      event_id: "event-" + seq, correlation_id: "request", schema_version: 1, recorded_at: "2026-01-02T12:00:00Z" }], false, effects);
  }
  return { state, effects, append };
}

const runEvents = PROJECTED_TYPES.filter(type => type.startsWith("WORKFLOW.RUN.") || type.startsWith("WORKFLOW.STAGE."));
it.each(runEvents)("retains %s in the event log without attaching an unidentified run to the selected project", type => {
  const { state, append } = timeline();
  append("PROJECT.REGISTRATION.RECORDED", { projectId: "current" });
  state.activeProjectId = "current";
  append(type, { project_id: "current" });
  append(type, { workflow_id: "unowned" });
  expect(state.dcb.slice(-2).map(e => e.type)).toEqual([type, type]);
  expect(state.workflowRuns).toEqual({});
  expect(state.subThreads).toEqual([]);
  expect(state.threads["current"] ?? []).toEqual([]);
});

it("resumes the tagged run's waiting and failed children without disturbing another run's children", () => {
  const { state, append } = timeline();
  const tags = { workflowId: "run", projectId: "project" };
  append("WORKFLOW.RUN.STARTED", {}, tags);
  for (const [id, status, workflowId] of [["a", "error", "run"], ["b", "waiting", "run"], ["c", "done", "run"], ["d", "waiting", "other"]]) {
    append("SUBTHREAD.SPAWN.RECORDED", { subThreadId: id, status, workflowId, projectId: "project" });
  }
  append("WORKFLOW.RUN.WAITING", { gate: "limits" }, tags);
  expect(state.workflowRuns["run"]?.waitingForLimits).toMatchObject({ accounts: [], accountIds: [], resumesAt: null });
  append("WORKFLOW.RUN.RESUMED", {}, tags);
  expect(state.workflowRuns["run"]?.waitingForLimits).toBeUndefined();
  expect(state.subThreads.map(s => [s.id, s.status])).toEqual([["a", "running"], ["b", "running"], ["c", "done"], ["d", "waiting"]]);
});

it.each([
  ["WORKFLOW.RUN.COMPLETED", { status: "dry_run_completed" }, "dry_run_completed"],
  ["WORKFLOW.RUN.COMPLETED", { dry_run: true }, "dry_run_completed"],
  ["WORKFLOW.RUN.COMPLETED", {}, "completed"],
  ["WORKFLOW.RUN.CANCELLED", { reason: "Stopped by owner" }, "cancelled"],
  ["WORKFLOW.RUN.REJECTED", { reason: "Decision refused" }, "rejected"],
] as const)("reads terminal run state from %s, variant %#", (type, payload, status) => {
  const { state, append } = timeline();
  append(type, payload, { workflowId: "run", projectId: "project" });
  expect(state.workflowRuns["run"]).toMatchObject({ projectId: "project", status, ...("reason" in payload ? { reason: payload.reason } : {}) });
});

it.each(["steer", "auto"])("routes tagged %s sends, waits and timeouts into the sender's history", mode => {
  const { state, append } = timeline();
  const tags = { threadId: "lead", targetThreadId: "worker", projectId: "source", targetProjectId: "target" };
  append("THREAD.AGENT_MESSAGE.SENT", { mode, targetThreadTitle: "Worker" }, tags);
  append("THREAD.AGENT_WAIT.STARTED", { wait_id: "wait", toThreadTitle: "Worker" }, tags);
  append("THREAD.AGENT_WAIT.FINISHED", { wait_id: "wait", timed_out: true, toThreadTitle: "Worker renamed" }, tags);
  expect(state.threads["source"]).toMatchObject([
    { kind: "agent_sent", fromThreadId: "lead", toThreadId: "worker", messageId: "event-1", outcome: mode === "steer" ? "steered" : "queued" },
    { kind: "agent_wait", id: "wait", status: "timed_out", timedOut: true, targetThreadTitle: "Worker renamed" },
  ]);
  expect(state.threads["target"] ?? []).toEqual([]);
});

it.each(["DEVICE.PAIRING.REJECTED", "DEVICE.PAIRING.EXPIRED"] as const)("removes only the tagged device's pending pairings on %s", type => {
  const { state, append } = timeline();
  for (const [deviceId, request_id] of [["one", "first"], ["two", "other"]] as const) {
    append("DEVICE.PAIRING.REQUESTED", { request_id }, { deviceId });
  }
  append(type, {}, { deviceId: "one" });
  expect(state.pendingPairings).toMatchObject([{ requestId: "other", deviceId: "two", label: "two", platform: "unknown" }]);
});

it("applies access changes to a device named only by its event tag", () => {
  const { state, append } = timeline();
  const tags = { deviceId: "portable" };
  append("DEVICE.PAIRING.APPROVED", null, tags);
  append("DEVICE.SESSION.STARTED", { generation: 3 }, tags);
  expect(state.pairedDevices).toMatchObject([{ deviceId: "portable", activeSessions: 1, generation: 3 }]);
  append("DEVICE.ACCESS.REVOKED", {}, tags);
  expect(state.pairedDevices[0]).toMatchObject({ status: "revoked", activeSessions: 0, pushEnabled: false });
  append("DEVICE.ACCESS.RESTORED", {}, tags);
  expect(state.pairedDevices[0]).toMatchObject({ status: "repair_required", repairRequired: true, generation: 3 });
  append("DEVICE.ACCESS.RESTORED", { status: "active", generation: 4 }, tags);
  expect(state.pairedDevices[0]).toMatchObject({ status: "active", revokedAt: null, generation: 4, repairRequired: false });
});

it.each(PROJECTED_TYPES.filter(type => type.startsWith("DEVICE.")))("ignores an unidentified %s event in device settings", type => {
  const { state, effects, append } = timeline();
  append("DEVICE.PAIRING.APPROVED", { deviceId: "current" });
  const version = state.deviceSyncVersion;
  append(type, {});
  expect(state.pairedDevices).toMatchObject([{ deviceId: "current", status: "active", generation: 1, activeSessions: 0 }]);
  expect(state.pendingPairings).toEqual([]);
  expect(state.deviceSyncVersion).toBe(version);
  expect(effects).toEqual([]);
});
