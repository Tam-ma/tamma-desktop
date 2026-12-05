import { usage } from "../../stores/usage.svelte";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import ThreadTreeInspector from "./ThreadTreeInspector.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  ui.treeSelection = null;
});
it("shows root and sibling details, per-thread waits, review columns and the workflow stage tab", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "project";
  daemon.state.subThreads = (["running", "done", "error"] as const).map((status) => ({
    id: "stage-" + status,
    title: "Stage " + status,
    projectId: "project",
    workflowStage: true,
    workflowId: "run",
    status,
    agent: "coder",
    isLead: false,
    lines: [],
    ...(status === "error"
      ? { failure: { code: "failed", message: "First error\nAdditional detail", details: {} } }
      : {}),
  }));
  const root = {
    thread_id: "main",
    project_id: "project",
    title: "Root",
    children: [
      {
        thread_id: "one",
        title: "Checks (one)",
        panel_id: "checks",
        work_state: "failed",
        last_error: "No result",
        model_id: "model-a",
        workspace_mode: "worktree",
        branch: "feature",
        provider_instance_id: "codex",
      },
      { thread_id: "two", title: "Checks (two)", panel_id: "checks", work_state: "idle", waiting_on: ["gone"] },
    ],
  };
  const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: { op: string; thread_id?: string } };
    return op.op === "thread_list"
      ? { threads: [root, { thread_id: "next", title: "Another root", project_id: "project" }] }
      : { root: op.thread_id === "next" ? { thread_id: "next", title: "Another root" } : root };
  });
  render(ThreadTreeInspector);
  const one = await screen.findByTestId("tree-select-one");
  expect(screen.getByRole("table")).toHaveTextContent("model-a");
  await fireEvent.click(one);
  expect(screen.getByRole("alert")).toHaveTextContent("No result");
  expect(screen.getByTestId("panel-matrix")).toHaveTextContent("worktree · feature");
  await fireEvent.click(screen.getByTestId("tree-select-two"));
  expect(screen.getByTestId("thread-waiting-limits")).toBeVisible();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByTestId("tree-open-subthread-stage-running")).toHaveTextContent("Working");
  expect(screen.getByTestId("tree-open-subthread-stage-done")).toHaveTextContent("✓");
  expect(screen.getByTestId("tree-open-subthread-stage-error")).toHaveTextContent("First error");
  await fireEvent.click(screen.getByTestId("tree-open-subthread-stage-error"));
  expect(ui.dockTab).toBe("stage-error");
  expect(ui.dockPanel).toBe("threads");
  await fireEvent.change(screen.getByLabelText("Root thread"), { target: { value: "next" } });
  expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "thread_tree", thread_id: "next" } });
  expect(await screen.findByTestId("tree-select-next")).toBeVisible();
  expect(screen.queryByRole("table")).toBeNull();
});

it("offers retry only for the selected thread's enabled accounts and removes the wait for another node", async () => {
  Object.assign(daemon.state, initialDaemonState());
  const limit = {
    state: "out" as const,
    usedPct: 100,
    window: null,
    resetsAt: null,
    checkedAt: null,
    stale: false,
    source: "unknown" as const,
    canAutoCheck: false,
  };
  const account = {
    id: "pool",
    label: "Team pool",
    provider: "codex",
    plan: "",
    authProfile: "",
    environment: "local",
    status: "exhausted",
    windows: [],
    credits: [],
    stale: false,
    unavailable: false,
    checkedAt: null,
    limit,
  };
  usage.snapshot = [
    account,
    { ...account, id: "off", checkEnabled: false },
    { ...account, id: "removed", status: "removed" },
  ];
  const root = {
    thread_id: "main",
    work_state: "idle",
    waiting_on: ["pool", "off", "removed", "absent"],
    children: [{ thread_id: "child" }],
  };
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) =>
    (args as { op: { op: string } }).op.op === "thread_list" ? { threads: [root] } : { root },
  );
  const tryAgain = vi.spyOn(usage, "tryAgain").mockResolvedValue("still_out");
  render(ThreadTreeInspector);
  await fireEvent.click(await screen.findByTestId("tree-select-main"));
  expect(screen.getByTestId("thread-waiting-limits")).toHaveTextContent("Team pool");
  const retry = screen.getByTestId("try-again");
  await fireEvent.click(retry);
  expect(tryAgain).toHaveBeenCalledExactlyOnceWith("pool");
  await fireEvent.click(screen.getByTestId("tree-select-child"));
  expect(screen.queryByTestId("try-again")).toBeNull();
  usage.snapshot = null;
});
