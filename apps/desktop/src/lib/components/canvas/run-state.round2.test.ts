import { tick } from "svelte";
import OrcThread from "./OrcThread.svelte";
import RunCompletionCard from "./RunCompletionCard.svelte";
import { normalizeLawhDecision } from "../../lawh/decisions";
import { usage } from "../../stores/usage.svelte";
import { normalizeTotals } from "../../usage/turn-costs";
import RunCostLine from "./RunCostLine.svelte";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { devruns, normalizeRun } from "../../devruns/devruns.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import DevRunCard from "./DevRunCard.svelte";
import CenterCanvas from "./CenterCanvas.svelte";

afterEach(() => {
  cleanup();
  devruns.reset();
  ui.setDockMode("open");
  ui.closeView();
  vi.restoreAllMocks();
});

it("keeps a running card available for retry if cancelling its run fails", async () => {
  const raw = {
    run_id: "build",
    project_id: "repo",
    thread_id: "orc:repo",
    kind: "coding",
    stage: "red",
    status: "active",
    last_error: "Build worker disconnected",
    summary: {},
  };
  const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    if ((args as { op: { op: string } }).op.op === "devruns_cancel") throw new Error("Cancellation unavailable");
    return raw;
  });
  render(DevRunCard, { run: normalizeRun(raw)! });
  expect(screen.getByTestId("devrun-retrying")).toHaveTextContent("Build worker disconnected");
  await fireEvent.click(screen.getByTestId("devrun-cancel"));
  expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "devruns_cancel", run_id: "build" } });
  expect(await screen.findByRole("alert")).toHaveTextContent("Cancellation unavailable");
  expect(screen.getByTestId("devrun-cancel")).toBeEnabled();
});

it("restores the open global view underneath a maximized sub-agent panel", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "idle";
  ui.openView("tasks");
  ui.setDockMode("maximized");
  render(CenterCanvas);
  expect(screen.getByTestId("subthread-dock")).toBeVisible();
  expect(screen.queryByTestId("global-view")).toBeNull();
  await fireEvent.click(screen.getByTestId("dock-maximize"));
  expect(screen.getByTestId("global-view")).toHaveAttribute("data-view", "tasks");
  expect(screen.getByTestId("subthread-dock")).toBeVisible();
});

it("shows estimated costs only for the selected run when an earlier totals request rejects late", async () => {
  let reject!: (error: Error) => void;
  const first = new Promise<never>((_resolve, fail) => {
    reject = fail;
  });
  const totals = vi
    .spyOn(usage, "turnTotals")
    .mockReturnValueOnce(first)
    .mockResolvedValue(
      normalizeTotals({
        total: { turns: 1, estimated_turns: 1, equivalent_cost_micros: 250000 },
        groups: { role: [{ key: "agent" }] },
      }),
    );
  const view = render(RunCostLine, { runId: "previous" });
  await view.rerender({ runId: "current", compact: true });
  const estimate = await screen.findByText("Some prices are estimates.");
  reject(new Error("Old run unavailable"));
  await new Promise<void>((resolve) => {
    setImmediate(resolve);
  });
  expect(estimate).toBeVisible();
  expect(screen.getByTestId("run-cost-summary")).toHaveTextContent("$0.25");
  expect(totals).toHaveBeenLastCalledWith({ run_id: "current", group_by: ["role"] });
});

it("consumes a thread jump once and leaves the requested message visible", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "idle";
  daemon.state.activeProjectId = "repo";
  daemon.state.threads["repo"] = [
    {
      kind: "message",
      id: "target",
      role: "user",
      author: "You",
      text: "Selected message",
      streaming: false,
      at: 1,
    },
  ];
  render(OrcThread);
  ui.jumpTarget = "target";
  await tick();
  expect(ui.jumpTarget).toBeNull();
  expect(screen.getByText("Selected message")).toBeVisible();
});

it("opens a pending decision for the completion's project when the exact workflow has no pending card", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.decisions = [
    normalizeLawhDecision({ decisionId: "unrelated", projectId: "elsewhere" })!,
    normalizeLawhDecision({ decisionId: "local", projectId: "repo" })!,
  ];
  vi.spyOn(usage, "turnTotals").mockResolvedValue(normalizeTotals({}));
  render(RunCompletionCard, {
    completion: {
      kind: "completion",
      id: "c",
      workflowId: "wf",
      projectId: "repo",
      verdict: "not_finished",
      checks: [],
      askedItems: [],
      summary: "Decision needed",
      nextStep: { label: "Answer decision", action: "answer_decision" },
      at: 1,
    },
  });
  await fireEvent.click(screen.getByTestId("completion-next-step"));
  expect(ui.focusDecision).toBe("local");
  expect(ui.rightTab).toBe("lawh");
});
