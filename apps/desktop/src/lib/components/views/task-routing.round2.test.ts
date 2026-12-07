import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { TaskItem } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import TasksBoard from "./TasksBoard.svelte";

const task: TaskItem = {
  id: "A",
  title: "First",
  status: "todo",
  priority: "low",
  milestoneId: "target",
  projectId: "repo",
  source: "github",
  url: "https://example.invalid/A",
  assignee: null,
  labels: ["planned"],
};
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  ui.closeView();
});

it("intersects project and milestone filters and restores the board when either is cleared", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "repo";
  daemon.state.milestones = [
    { id: "target", name: "Release", projectId: "repo", targetDate: "2026-02-01", progress: 0.5 },
    { id: "future", name: "Later", projectId: "elsewhere", targetDate: null, progress: 0 },
  ];
  daemon.state.tasks = [
    task,
    { ...task, id: "B", projectId: "elsewhere", source: "jira", priority: "urgent" },
    { ...task, id: "C", milestoneId: null, projectId: null, url: "", source: "linear", status: "done" },
  ];
  render(TasksBoard);
  const todo = within(screen.getByTestId("column-todo"));
  expect(todo.getAllByRole("article").map((row) => row.dataset["testid"])).toEqual(["task-B", "task-A"]);
  const milestone = screen.getByRole("button", { name: /Release.*50%/ });
  await fireEvent.click(milestone);
  expect(screen.queryByTestId("task-C")).toBeNull();
  await fireEvent.click(screen.getByRole("button", { name: "This project" }));
  expect(screen.queryByTestId("task-B")).toBeNull();
  expect(screen.getByTestId("tasks-summary")).toHaveTextContent(/1 issue.*GitHub/);
  await fireEvent.click(milestone);
  expect(milestone).toHaveAttribute("aria-pressed", "false");
  await fireEvent.click(screen.getByRole("button", { name: "All projects" }));
  await fireEvent.click(screen.getByRole("button", { name: "All milestones" }));
  expect(screen.getByTestId("task-C")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Work on C in chat" })).toBeNull();
});
it("surfaces tracker open errors and leaves a refused focus request on the board", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.tasks = [task];
  const open = vi.spyOn(daemon, "request").mockRejectedValue("Browser unavailable");
  const focus = vi.spyOn(daemon, "focusTask").mockRejectedValue(new Error("Work unavailable"));
  render(TasksBoard);
  await fireEvent.click(screen.getByRole("button", { name: "A" }));
  expect(open).toHaveBeenCalledWith("open_external", { url: task.url });
  expect(screen.getByRole("alert")).toHaveTextContent("Browser unavailable");
  await fireEvent.click(screen.getByRole("button", { name: "Work on A in chat" }));
  expect(focus).toHaveBeenCalledWith("A", "repo");
  expect(screen.getByRole("alert")).toHaveTextContent("Work unavailable");
});
it("opens the connectors settings from an empty board", async () => {
  Object.assign(daemon.state, initialDaemonState());
  render(TasksBoard);
  await fireEvent.click(screen.getByTestId("tasks-connect"));
  expect(ui.settingsSection).toBe("connectors");
});
