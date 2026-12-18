import { applyStoredEvents, projectStoredEvent } from "../../stores/projection";
import { devruns, normalizeRun } from "../../devruns/devruns.svelte";
import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { SubThread } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import SubThreadView from "./SubThreadView.svelte";

const sub: SubThread = {
  id: "w:implement", workflowId: "w", workflowStage: true, projectId: "repo",
  agent: "developer", title: "Implement", status: "running", lines: [],
};

beforeEach(() => {
  vi.useFakeTimers();
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  daemon.state.workflowRuns["w"] = {
    projectId: "repo", workflowId: "w", currentStageId: "implement", status: "waiting",
    stages: {}, definitionId: null, issueId: null, updatedAt: 1, codingWait: { kind: "coding", step: "green" },
  };
});

afterEach(() => {
  cleanup();
  devruns.reset();
  delete daemon.state.workflowRuns["w"];
  vi.restoreAllMocks();
  vi.useRealTimers();
});

it("tracks the current stage's delegated turn, step and tool across snapshots without losing the cursor", async () => {
  const call = vi.spyOn(daemon, "call").mockImplementation(async (op) => {
    if (op.op === "provider_turn_list") return { turns: [
      { project_id: "repo", sub_thread_id: "w:implement", turn_id: "old" },
      { project_id: "repo", sub_thread_id: "w:coding", turn_id: "owned" },
      { project_id: "repo", sub_thread_id: "other:coding", turn_id: "other" },
      { project_id: "other", sub_thread_id: "w:coding", turn_id: "wrong" },
    ] };
    if (op.op !== "provider_turn_events" || op.turn_id !== "owned") return {};
    return { next_after_seq: 2, events: op.after_seq === 0 ? [
      { event: { type: "tool_call_started", name: "Read", call_id: "a", input: "private arguments" } },
      { event: { type: "text_delta", text: "Checking" } },
    ] : [
      { event: { type: "tool_call_completed", call_id: "a" } },
      { event: { type: "text_delta", text: " assertions" } },
    ] };
  });
  const view = render(SubThreadView, { sub });
  await vi.advanceTimersByTimeAsync(0);
  expect(screen.getByText(/making the tests pass/)).toBeVisible();
  expect(screen.getByText(/Read/)).toBeVisible();
  expect(screen.queryByText(/private arguments/)).toBeNull();
  expect(screen.getByText("Checking")).toBeVisible();
  daemon.state.workflowRuns["w"]!.codingWait!.step = "verify";
  await view.rerender({ sub: { ...sub } });
  await vi.advanceTimersByTimeAsync(500);
  expect(call).toHaveBeenLastCalledWith(expect.objectContaining({ turn_id: "owned", after_seq: 2 }));
  expect(screen.getByText("Checking assertions")).toBeVisible();
  expect(screen.getByText(/running every check/)).toBeVisible();
  expect(screen.queryByText(/Read/)).toBeNull();
});

it("shows elapsed time for silence, including incomplete JSON, and never follows a sibling stage", async () => {
  const call = vi.spyOn(daemon, "call").mockImplementation(async (op) => op.op === "provider_turn_list"
    ? { turns: [{ project_id: "repo", sub_thread_id: "w:coding", turn_id: "sibling" }] }
    : {});
  const other = { ...sub, id: "w:brief" };
  const view = render(SubThreadView, { sub: other });
  await vi.advanceTimersByTimeAsync(3000);
  await view.rerender({ sub: { ...other } });
  await vi.advanceTimersByTimeAsync(2000);
  expect(screen.getByText(/Waiting for output/)).toHaveTextContent("Waiting for output · 0:05");
  expect(call).not.toHaveBeenCalledWith(expect.objectContaining({ op: "provider_turn_events" }));
  call.mockImplementation(async (op) => op.op === "provider_turn_list"
    ? { turns: [{ project_id: "repo", sub_thread_id: "w:brief", turn_id: "current" }] }
    : { events: [{ event: { type: "text_delta", text: "{" } }] });
  await vi.advanceTimersByTimeAsync(500);
  expect(screen.getByText(/Waiting for output/)).toBeVisible();
  view.unmount();
  expect(vi.getTimerCount()).toBe(0);
});

it("ignores finished output from an earlier attempt and preserves the cursor across steps in the new one", async () => {
  function emit(type: string, ms: number, payload: Record<string, unknown>) {
    projectStoredEvent(daemon.state, {
      type, event_id: String(ms), seq: String(ms), recorded_at: new Date(ms).toISOString(),
      schema_version: 1, correlation_id: "", tags: [], payload,
    }, []);
  }
  const turn = { project_id: "repo", sub_thread_id: "w:coding" };
  const turns = [{ ...turn, turn_id: "old", status: "completed", started_at_ms: 1000 }];
  const call = vi.spyOn(daemon, "call").mockImplementation(async (op) => {
    if (op.op === "provider_turn_list") return { turns };
    if (op.op !== "provider_turn_events") return {};
    const old = op.turn_id === "old";
    return { status: old ? "completed" : "running", next_after_seq: 3, events: [
      { event: { type: "text_delta", text: old ? "Earlier fix" : op.after_seq ? " underway" : "Repair" } },
    ] };
  });
  const attempt = { projectId: "repo", workId: "w", kind: "coding", stage: "green" };
  emit("DEVRUN.RUN.STARTED", 900, { ...attempt, runId: "first" });
  render(SubThreadView, { sub });
  await vi.advanceTimersByTimeAsync(0);
  expect(screen.getByText("Earlier fix")).toBeVisible();

  const repair = { ...attempt, runId: "repair" };
  emit("DEVRUN.RUN.STARTED", 2000, repair);
  await vi.advanceTimersByTimeAsync(2000);
  expect(screen.queryByText("Earlier fix")).toBeNull();
  expect(screen.getByText(/Waiting for output/)).toHaveTextContent("0:02");

  // The turn may already have started before the workflow publishes its wait.
  turns.push({ ...turn, turn_id: "new", status: "running", started_at_ms: 2100 });
  emit("WORKFLOW.RUN.WAITING", 2200, {
    workflow_id: "w", project_id: "repo", stage_id: "implement", gate: "devrun",
    bookmark_id: "repair", waiting_on: "coding", coding: { kind: "coding", step: "green" },
  });
  await vi.advanceTimersByTimeAsync(500);
  expect(screen.getByText("Repair")).toBeVisible();
  emit("DEVRUN.RUN.STEPPED", 2500, { ...repair, stage: "verify" });
  await vi.advanceTimersByTimeAsync(500);
  expect(call).toHaveBeenLastCalledWith(expect.objectContaining({ turn_id: "new", after_seq: 3 }));
  expect(screen.getByText("Repair underway")).toBeVisible();
});

function replayWait() {
  applyStoredEvents(daemon.state, [{
    type: "WORKFLOW.RUN.WAITING", event_id: "5400", seq: "5400",
    recorded_at: new Date(3000).toISOString(), schema_version: 1, correlation_id: "", tags: [],
    payload: {
      workflow_id: "w", project_id: "repo", stage_id: "implement", gate: "devrun",
      bookmark_id: "current", waiting_on: "coding", coding: { kind: "coding", step: "green" },
    },
  }], true, []);
  const stage = daemon.state.subThreads.find((s) => s.id === sub.id)!;
  expect(stage.status).toBe("running");
  return stage;
}

it.each([false, true])("shows the current turn that predates a replayed wait (run metadata: %s)", async (hasRun) => {
  const stage = replayWait();
  if (hasRun) devruns.runs = [normalizeRun({
    run_id: "current", project_id: "repo", work_workflow_id: "w", kind: "coding", started_at_ms: 2500,
  })!];
  const call = vi.spyOn(daemon, "call").mockImplementation(async (op) => {
    if (op.op === "provider_turn_list") return { turns: [
      { project_id: "repo", sub_thread_id: "w:coding", turn_id: "previous", status: "completed", started_at_ms: 1000 },
      { project_id: "repo", sub_thread_id: "w:coding", turn_id: "new", status: "running", started_at_ms: 2900 },
    ] };
    if (op.op !== "provider_turn_events") return {};
    return { status: "running", next_after_seq: 1, events: op.after_seq ? [] : [
      { event: { type: "text_delta", text: "Current coding work" } },
    ] };
  });
  render(SubThreadView, { sub: stage });
  await vi.advanceTimersByTimeAsync(5000);
  expect(call).toHaveBeenCalledWith(expect.objectContaining({ op: "provider_turn_events", turn_id: "new", after_seq: 0 }));
  expect(screen.getByText("Current coding work")).toBeVisible();
  expect(screen.queryByText(/Waiting for output/)).toBeNull();
});

it("rejects the previous repair on partial replay when the matching run supplies its actual start", async () => {
  const stage = replayWait();
  devruns.runs = [normalizeRun({
    run_id: "current", project_id: "repo", work_workflow_id: "w", kind: "coding", started_at_ms: 2500,
  })!];
  const call = vi.spyOn(daemon, "call").mockResolvedValue({ turns: [
    { project_id: "repo", sub_thread_id: "w:coding", turn_id: "previous", status: "completed", started_at_ms: 1000 },
  ] });
  render(SubThreadView, { sub: stage });
  await vi.advanceTimersByTimeAsync(5000);
  expect(call).not.toHaveBeenCalledWith(expect.objectContaining({ op: "provider_turn_events" }));
  expect(screen.getByText(/Waiting for output/)).toHaveTextContent("0:05");
});
