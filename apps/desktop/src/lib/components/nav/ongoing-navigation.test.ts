import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it } from "vitest";
import { devruns, normalizeRun as devRun } from "../../devruns/devruns.svelte";
import { requirements, normalizeRun as requirementsRun } from "../../requirements/requirements.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import OngoingWorkflows from "./OngoingWorkflows.svelte";

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.projects = ["alpha", "beta"].map(id => ({ id, name: id, scratch: false, branch: null, pr: null,
    status: "running", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false }));
  requirements.runs = [requirementsRun({ run_id: "ask", thread_id: "orc:alpha", project_id: "alpha",
    title: "Export format", started_at_ms: 2, waiting_for_you: true })!];
  devruns.runs = [
    devRun({ run_id: "debug", kind: "debug", project_id: "beta", title: "Find failure", started_at_ms: 1 })!,
    devRun({ run_id: "code", kind: "coding", project_id: "alpha", title: "Add tests", started_at_ms: 3 })!,
    devRun({ run_id: "closed", kind: "coding", project_id: "beta", status: "done" })!,
  ];
  ui.view = "inbox";
});
afterEach(() => {
  cleanup();
  devruns.reset();
  requirements.reset();
  ui.closeView();
});

it.each([
  ["debug", "beta"], ["ask", "alpha"], ["code", "alpha"],
])("opens the owning project and focuses ongoing run %s", async (id, project) => {
  render(OngoingWorkflows);
  const rows = screen.getAllByTestId("nav-ongoing-row");
  expect(rows.map(r => r.dataset["run"])).toEqual(["debug", "ask", "code"]);
  await fireEvent.click(rows.find(r => r.dataset["run"] === id)!);
  expect((id === "ask" ? requirements : devruns).focusRun).toBe(id);
  expect(daemon.state.activeProjectId).toBe(project);
  expect(ui.view).toBe("orc");
});

it("shows Waiting for update on ongoing requirements and devruns paused for an app update", () => {
  requirements.runs = [
    requirementsRun({
      run_id: "ask-upd",
      thread_id: "orc:alpha",
      project_id: "alpha",
      title: "Export format",
      started_at_ms: 1,
      waiting_for_you: false,
      last_error: "Update Tamma to continue.",
      last_error_code: "PROTOCOL.UPDATE_REQUIRED",
    })!,
  ];
  devruns.runs = [
    devRun({
      run_id: "code-upd",
      kind: "coding",
      project_id: "alpha",
      title: "Add tests",
      started_at_ms: 2,
      last_error: "Update Tamma to continue.",
      last_error_code: "TAMMA_AI.CLIENT_UPDATE_REQUIRED",
    })!,
  ];
  render(OngoingWorkflows);
  const stages = screen.getAllByTestId("nav-ongoing-stage").map((el) => el.textContent);
  expect(stages).toEqual(["Waiting for update", "Waiting for update"]);
});
