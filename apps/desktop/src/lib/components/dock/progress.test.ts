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
