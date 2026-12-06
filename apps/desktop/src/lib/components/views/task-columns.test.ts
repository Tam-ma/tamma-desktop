import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { TaskItem, TaskPriority, TaskStatus } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import TasksBoard from "./TasksBoard.svelte";

const statuses = { backlog: "Backlog", todo: "Todo", in_progress: "In progress", in_review: "In review", done: "Done" } satisfies Record<TaskStatus, string>;
const priorities = { urgent: "Urgent", high: "High", medium: "Medium", low: "Low", none: "No priority" } satisfies Record<TaskPriority, string>;

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  Object.assign(daemon.state, initialDaemonState());
});

it("projects each status and priority to its column and filters issues to the chosen project", async () => {
  const ordered = Object.keys(priorities) as TaskPriority[];
  daemon.state.tasks = (Object.keys(statuses) as TaskStatus[]).flatMap(status =>
    [...ordered].reverse().map((priority): TaskItem => ({ id: status + "-" + priority, status, priority,
      title: "Check " + priority, labels: [], assignee: null, source: "github", url: "",
      milestoneId: null, projectId: priority === "high" ? "other" : "project" })));
  daemon.state.activeProjectId = "project";
  render(TasksBoard);
  for (const [status, label] of Object.entries(statuses)) {
    const column = within(screen.getByRole("region", { name: label }));
    expect(column.getAllByRole("img").map(img => img.getAttribute("aria-label")))
      .toEqual(ordered.map(priority => "Priority " + priorities[priority]));
    expect(column.queryAllByRole("button", { name: /in chat$/ })).toHaveLength(status === "done" ? 0 : ordered.length);
  }
  await fireEvent.click(screen.getByRole("button", { name: "This project" }));
  expect(screen.getByTestId("tasks-summary")).toHaveTextContent("20");
  expect(screen.queryByTestId("task-backlog-high")).toBeNull();
});
