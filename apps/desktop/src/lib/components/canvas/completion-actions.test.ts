import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { CompletionNextAction, RunCompletionItem } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import RunCompletionCard from "./RunCompletionCard.svelte";

const actions = {
  rerun_tests: ["Run the configured checks", "Re-run tests"],
  merge_branch: ["Merge this branch locally", "Check again"],
  continue: ["Continue cleaning up the warnings", "Continue"],
  address_review: ["Handle 3 notes about retries", "Address 3 review comments"],
  answer_decision: ["Confirm with the reviewer", "Confirm completion"],
} satisfies Record<CompletionNextAction, [string, string]>;

function completion(action: CompletionNextAction): RunCompletionItem {
  return { kind: "completion", id: "completion", at: 1, projectId: "source", workflowId: "run",
    verdict: "not_finished", checks: [], askedItems: [], summary: "Needs attention",
    nextStep: { action, label: actions[action][0] } };
}
beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.projects = ["source", "other"].map(id => ({ id, name: id, scratch: false, branch: "main",
    pr: null, status: "running", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false }));
  daemon.state.activeProjectId = "other";
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  ui.focusDecision = null;
});

it.each(Object.keys(actions) as CompletionNextAction[])("%s routes its primary action to the matching run or thread", async action => {
  const request = vi.spyOn(daemon, "request").mockResolvedValue({});
  if (action === "answer_decision") {
    for (const workflowId of ["other-run", "run"]) {
      daemon.state.decisions.push({ id: workflowId + "-question", projectId: "source", workflowId, title: "Confirm",
        summary: "", url: "", status: "pending", at: 0, severity: "normal", options: [], myVote: null, lockedOption: null });
    }
  }
  render(RunCompletionCard, { completion: completion(action) });
  await fireEvent.click(screen.getByRole("button", { name: actions[action][1] }));
  switch (action) {
    case "merge_branch":
    case "rerun_tests":
      expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "workflow_resume", workflow_id: "run",
        wait: false, ...(action === "rerun_tests" ? { force_retest: true } : {}) } });
      break;
    case "answer_decision":
      expect(ui.focusDecision).toBe("run-question");
      expect(ui.rightTab).toBe("lawh");
      break;
    case "continue":
    case "address_review":
      expect(daemon.state.threads["source"]).toEqual([expect.objectContaining({ role: "user", text: actions[action][0] })]);
      expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "orc_chat", project_id: "source",
        text: actions[action][0], command_id: daemon.state.threads["source"]![0]!.id } });
      break;
  }
});

it("restores Check again after a failed resume so the person can retry", async () => {
  const request = vi.spyOn(daemon, "request").mockResolvedValue({});
  render(RunCompletionCard, { completion: completion("merge_branch") });
  const retry = screen.getByRole("button", { name: "Check again" });
  request.mockRejectedValueOnce(new Error("offline"));
  await fireEvent.click(retry);
  expect(screen.getByRole("alert")).toBeVisible();
  await fireEvent.click(retry);
  expect(request.mock.calls.filter(([, args]) => (args as { op: { op: string } }).op.op === "workflow_resume")).toHaveLength(2);
  expect(screen.queryByRole("alert")).toBeNull();
});

it("names the nested repositories that hold work back, from the local read only", async () => {
  const request = vi.spyOn(daemon, "request").mockResolvedValue({ project: '"libs/n"', checkout: null });
  const ready = { ...completion("merge_branch"), verdict: "ready_to_merge" as const,
    readyToMerge: { branch: "tamma/run", command: "git merge tamma/run", message: "Merge it." } };
  render(RunCompletionCard, { completion: ready });
  expect(await screen.findByTestId("completion-nested-project")).toHaveTextContent('"libs/n"');
  expect(screen.queryByTestId("completion-nested-checkout")).toBeNull();
  expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "workflow_nested_changes", workflow_id: "run" } });
  cleanup();

  // Landed, and its checkout was kept.
  request.mockResolvedValue({ project: null, checkout: '"vendored"' });
  render(RunCompletionCard, { completion: { ...completion("continue"), verdict: "all_done", nextStep: null,
    checks: [{ id: "landed", ok: true, reason: "" }] } });
  expect(await screen.findByTestId("completion-nested-checkout")).toHaveTextContent('\u2068"vendored"\u2069');
  cleanup();

  // No answer: the card stays as it is. Work that isn't done yet doesn't ask.
  request.mockRejectedValue(new Error("offline"));
  render(RunCompletionCard, { completion: ready });
  expect(screen.getByTestId("ready-to-merge-message")).toHaveTextContent("Merge it.");
  cleanup();
  request.mockClear();
  render(RunCompletionCard, { completion: completion("continue") });
  expect(request.mock.calls.filter(([, args]) => (args as { op: { op: string } }).op.op === "workflow_nested_changes")).toEqual([]);
});

it("drops the step once the run moved on, but keeps the merge step of work ready to merge", () => {
  render(RunCompletionCard, { completion: { ...completion("continue"), closed: true } });
  expect(screen.queryByTestId("completion-next-step")).not.toBeInTheDocument();
  expect(screen.getByTestId("run-completion-card")).toHaveClass("border-line");
  cleanup();

  render(RunCompletionCard, { completion: { ...completion("merge_branch"), closed: true, verdict: "ready_to_merge",
    readyToMerge: { branch: "tamma/run", command: "git merge tamma/run", message: "Merge it." } } });
  expect(screen.getByTestId("completion-next-step")).toHaveTextContent("Check again");
  expect(screen.getByTestId("run-completion-card")).toHaveClass("border-line");
});
