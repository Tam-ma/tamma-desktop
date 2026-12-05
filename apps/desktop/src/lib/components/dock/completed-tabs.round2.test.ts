import { cleanup, render, screen, within, fireEvent } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import SubThreadDock from "./SubThreadDock.svelte";

afterEach(cleanup);
it("selects a finished stage from the Done menu and distinguishes a confirmed lead from its completed delegates", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "repo";
  daemon.state.subThreads = ["lead", "helper", "worker"].map((agent) => ({
    id: agent,
    projectId: "repo",
    workflowId: "wf",
    workflowStage: agent === "lead",
    title: agent === "worker" ? "" : "Work",
    agent,
    isLead: agent === "lead",
    status: "done",
    lines: [],
  }));
  daemon.state.completions = {
    wf: {
      id: "check",
      kind: "completion",
      at: 1,
      projectId: "repo",
      workflowId: "wf",
      verdict: "all_done",
      checks: [],
      askedItems: [],
      summary: "",
      nextStep: null,
    },
  };
  ui.dockTab = null;
  ui.dockSplit = false;
  ui.setDockPanel("threads");
  render(SubThreadDock);
  expect(screen.getByTestId("subthread-view")).toHaveAttribute("data-subthread", "lead");
  const user = userEvent.setup();
  await user.click(screen.getByTestId("dock-done-menu"));
  const menu = within(await screen.findByRole("menu", { hidden: true }));
  expect(menu.getAllByTestId("dock-subagent-done")).toHaveLength(2);
  expect(menu.getByTestId("dock-done-helper")).toHaveTextContent("@helper — Work");
  expect(menu.getByTestId("dock-done-worker")).toHaveTextContent("@worker");
  await user.click(menu.getByTestId("dock-done-helper"));
  expect(screen.getByTestId("subthread-view")).toHaveAttribute("data-subthread", "helper");
});

it("switches panel navigation between the empty tree, terminal and agents", async () => {
  Object.assign(daemon.state, initialDaemonState());
  ui.setDockPanel("threads");
  const request = vi.spyOn(daemon, "request").mockResolvedValue({});
  try {
    render(SubThreadDock);
    await fireEvent.click(screen.getByTestId("dock-panel-tree"));
    expect(screen.getByTestId("thread-tree")).toHaveTextContent("No threads yet");
    await fireEvent.click(screen.getByTestId("dock-panel-terminal"));
    expect(screen.getByTestId("terminal-pane")).toHaveTextContent("No terminals yet");
    await fireEvent.click(screen.getByTestId("dock-panel-threads"));
    expect(screen.getByTestId("dock-empty")).toBeVisible();
  } finally {
    request.mockRestore();
  }
});
