import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import type { SubThread } from "../../ipc/types";
import SubThreadView from "./SubThreadView.svelte";

const sub: SubThread = {
  id: "child",
  agent: "coder",
  title: "Build",
  status: "running",
  projectId: "repo",
  lines: [],
};
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("follows only this child's live turn, resumes its cursor and drops earlier text when the turn changes", async () => {
  vi.useFakeTimers();
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  let turn = "one";
  let text = "First output";
  const call = vi.spyOn(daemon, "call").mockImplementation(async (op) => {
    if (op.op === "provider_turn_list")
      return {
        turns: [
          { status: "completed", turn_id: "finished", sub_thread_id: "child", project_id: "repo" },
          { status: "running", turn_id: "unrelated", sub_thread_id: "child", project_id: "other" },
          { status: "running", turn_id: turn, sub_thread_id: "child", project_id: "repo" },
        ],
      };
    return {
      events: [{ event: { type: "started" } }, { event: { type: "text_delta", text } }],
      next_after_seq: 4,
    };
  });
  const mounted = render(SubThreadView, { sub });
  await vi.advanceTimersByTimeAsync(0);
  expect(screen.getByText("First output")).toBeVisible();
  text = " continued";
  await vi.advanceTimersByTimeAsync(500);
  expect(call).toHaveBeenCalledWith({ op: "provider_turn_events", turn_id: "one", after_seq: 4, limit: 200 });
  expect(screen.getByText("First output continued")).toBeVisible();
  turn = "two";
  text = "New output";
  await vi.advanceTimersByTimeAsync(500);
  expect(call).toHaveBeenLastCalledWith({ op: "provider_turn_events", turn_id: "two", after_seq: 0, limit: 200 });
  expect(screen.queryByText("First output continued")).toBeNull();
  expect(screen.getByText("New output")).toBeVisible();
  mounted.unmount();
  call.mockClear();
  await vi.advanceTimersByTimeAsync(1000);
  await tick();
  expect(call).not.toHaveBeenCalled();
});

it("retains the typed message when steering fails and sends it to the same child on retry", async () => {
  daemon.connection.phase = "idle";
  const steer = vi
    .spyOn(daemon, "steerSubThread")
    .mockRejectedValueOnce(new Error("unavailable"))
    .mockResolvedValue("Queued for review");
  render(SubThreadView, { sub });
  const input = screen.getByTestId("subthread-direct-input");
  await fireEvent.input(input, { target: { value: "  Check the parser  " } });
  await fireEvent.click(screen.getByTestId("subthread-direct-send"));
  expect(screen.getByRole("alert")).toBeVisible();
  expect(input).toHaveValue("  Check the parser  ");
  await fireEvent.click(screen.getByTestId("subthread-direct-send"));
  expect(steer).toHaveBeenLastCalledWith(sub, "Check the parser");
  expect(screen.getByRole("status")).toHaveTextContent("Queued for review");
  expect(input).toHaveValue("");
});
