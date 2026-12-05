import { devruns, normalizeRun } from "../../devruns/devruns.svelte";
import OngoingWorkflows from "./OngoingWorkflows.svelte";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { Project } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import LeftNav from "./LeftNav.svelte";
import ProjectRow from "./ProjectRow.svelte";

const project: Project = {
  id: "repo",
  name: "Example",
  scratch: false,
  branch: null,
  pr: null,
  status: "idle",
  currentTask: "",
  activeSubThreads: 0,
  pendingDecisions: 2,
  completed: true,
};
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  ui.closeView();
  ui.paletteOpen = false;
});

it("opens search, selects scratch and marks its conversations read", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.projects = [project, { ...project, id: "scratch", completed: false, scratch: true }];
  daemon.state.activeProjectId = project.id;
  daemon.state.unreadAgentMessages = { scratch: ["msg"] };
  ui.openView("tasks");
  render(LeftNav);
  await fireEvent.click(screen.getByTestId("nav-search"));
  expect(ui.paletteOpen).toBe(true);
  await fireEvent.click(screen.getByTestId("nav-scratch"));
  expect(daemon.state.activeProjectId).toBe("scratch");
  expect(daemon.hasUnreadAgentMessages("scratch")).toBe(false);
  expect(ui.view).toBe("orc");
  expect(screen.getByTestId("nav-scratch")).toHaveAttribute("aria-current", "page");
});
it.each([new Error("Cannot change"), "Cannot change"])(
  "retains a completed project when reactivation is refused",
  async (failure) => {
    const set = vi.spyOn(daemon, "setProjectCompleted").mockRejectedValue(failure);
    render(ProjectRow, { project });
    await fireEvent.click(screen.getByRole("button", { name: "Re-activate Example" }));
    expect(set).toHaveBeenCalledWith("repo", false);
    expect(await screen.findByRole("alert")).toHaveTextContent("Cannot change");
    expect(screen.getByTitle("2 decisions waiting for you")).toBeVisible();
  },
);

it("updates the age of ongoing work at the minute, hour and day boundaries", async () => {
  vi.useFakeTimers();
  const now = new Date("2026-01-04T12:00:00Z").getTime();
  vi.setSystemTime(now);
  try {
    Object.assign(daemon.state, initialDaemonState());
    devruns.runs = [30000, 3570000, 86370000].map(
      (ago, index) =>
        normalizeRun({
          run_id: "work-" + index,
          project_id: "repo",
          thread_id: "orc:repo",
          kind: "coding",
          stage: "red",
          status: "active",
          started_at_ms: now - ago,
        })!,
    );
    render(OngoingWorkflows);
    expect(screen.getByText("just now")).toBeVisible();
    await vi.advanceTimersByTimeAsync(30000);
    for (const unit of [/1 min ago/, /1 hr ago/, /1 day ago/]) expect(screen.getByText(unit)).toBeVisible();
  } finally {
    devruns.reset();
    vi.useRealTimers();
  }
});
