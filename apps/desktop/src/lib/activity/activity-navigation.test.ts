import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { daemon } from "../stores/daemon.svelte";
import { initialDaemonState } from "../stores/reducer";
import { ui } from "../stores/ui.svelte";
import ActivityView from "./ActivityView.svelte";
import ActivityReplay from "./ActivityReplay.svelte";

const event = { id: "first", seq: "1", at: "2026-01-01", project_id: "project", run_id: "run", title: "Step one", category: "change" };
const props = { projectId: "project", runId: "run", onClose: () => {} };
beforeEach(() => {
  daemon.state = initialDaemonState();
  daemon.state.projects = [{ registered: true, id: "project", name: "Example", scratch: false,
    branch: null, pr: null, status: "idle", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false }];
  daemon.state.activeProjectId = "project";
  ui.view = "activity";
  ui.focusCheckpoint = null;
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe("activity navigation", () => {
  it("opens the recorded checkpoint and the thread for the selected request", async () => {
    daemon.state.subThreads = [{ id: "thread", projectId: "project", workflowId: "run", agent: "agent", title: "Thread", status: "running", lines: [] }];
    vi.spyOn(daemon, "call").mockResolvedValue({ items: [{ ...event, link: { kind: "diff", checkpoint_id: "checkpoint" } }] });
    ui.showDiffPrTab = true;
    render(ActivityView);
    await fireEvent.click(await screen.findByRole("button", { name: "Step one" }));
    await fireEvent.click(screen.getByRole("button", { name: "Open diff" }));
    expect(ui.focusCheckpoint).toBe("checkpoint");
    await fireEvent.click(screen.getByRole("button", { name: "Open request" }));
    expect([ui.dockPanel, ui.dockMode, ui.dockTab, ui.view]).toEqual(["threads", "open", "thread", "orc"]);
    ui.showDiffPrTab = false;
  });

  it("with the Diff / PR tab hidden, says how to show it and remembers no checkpoint to jump to later", async () => {
    ui.showDiffPrTab = false;
    ui.focusCheckpoint = null;
    vi.spyOn(daemon, "call").mockResolvedValue({ items: [{ ...event, link: { kind: "diff", checkpoint_id: "checkpoint" } }] });
    render(ActivityView);
    await fireEvent.click(await screen.findByRole("button", { name: "Step one" }));
    await fireEvent.click(screen.getByRole("button", { name: "Open diff" }));
    expect(ui.focusCheckpoint).toBeNull();
    expect(ui.notice?.action).toBeDefined();
  });

  it.each(["Open request", "Replay work"])("opens a historical replay via %s and returns to the timeline", async name => {
    vi.spyOn(daemon, "call").mockImplementation(async op =>
      op.op === "activity_list" ? { items: [event] } : { steps: [] });
    render(ActivityView);
    await fireEvent.click(await screen.findByRole("button", { name: "Step one" }));
    await fireEvent.click(screen.getByRole("button", { name }));
    expect(await screen.findByText("No recorded steps for this request.")).toBeInTheDocument();
    await fireEvent.click(screen.getByRole("button", { name: "Close replay" }));
    expect(screen.getByRole("button", { name: "Step one" })).toBeInTheDocument();
  });

  it("shows the open failure beside the originating pull request", async () => {
    const url = "https://example.invalid/pulls/123";
    vi.spyOn(daemon, "call").mockResolvedValue({ items: [{ ...event, link: { kind: "pr", url } }] });
    const open = vi.spyOn(daemon, "request").mockRejectedValue(new Error("Unavailable"));
    render(ActivityView);
    await fireEvent.click(await screen.findByRole("button", { name: "Step one" }));
    await fireEvent.click(screen.getByRole("button", { name: "Open pull request" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Activity could not be loaded");
    expect(open).toHaveBeenCalledWith("open_external", { url });
  });

  it("shows the empty filtered result only after retrying a failed listing", async () => {
    vi.spyOn(daemon, "call").mockRejectedValueOnce(new Error("Offline")).mockResolvedValue({ items: [] });
    render(ActivityView);
    expect(await screen.findByRole("alert")).toHaveTextContent("Try again");
    await fireEvent.change(screen.getByTestId("activity-kind-filter"), { target: { value: "approvals" } });
    expect(await screen.findByText("Nothing matches these filters.")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("explains a failed replay listing", async () => {
    vi.spyOn(daemon, "call").mockRejectedValue(new Error("Unavailable"));
    render(ActivityReplay, { props });
    expect(await screen.findByRole("alert")).toHaveTextContent("Activity could not be loaded");
    expect(screen.queryByTestId("replay-position")).toBeNull();
  });

  it("displays a partial replay, decision metadata, and unavailable historical state", async () => {
    const next = { ...event, id: "second", seq: 2, category: "approval", title: "Approval",
      agent_label: "Reviewer", detail: "Updated release notes", decision: {
        id: "d1", action: "Control a run", answered_by: "Reviewer", reason: "Requested", outcome: "Proceed",
      } };
    vi.spyOn(daemon, "call").mockImplementation(async op => {
      if (op.op === "activity_replay") return { steps: [event, next], truncated: true };
      if (op.op === "activity_replay_state" && op.seq === "1") return { run: { id: "run", status: "Stopped" } };
      throw new Error("No history");
    });
    render(ActivityReplay, { props });
    expect(await screen.findByText("This replay shows the first 2 recorded steps.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Previous step" })).toBeDisabled();
    await fireEvent.click(screen.getByRole("button", { name: "Next step" }));
    expect(await screen.findByText("This historical step is no longer available.")).toBeInTheDocument();
    for (const label of ["Manage a request", "Proceed", "Requested", "Updated release notes"]) {
      expect(screen.getByTestId("replay-step")).toHaveTextContent(label);
    }
    expect(screen.getByRole("button", { name: "Next step" })).toBeDisabled();
    await fireEvent.click(screen.getByRole("button", { name: "Previous step" }));
    await waitFor(() => expect(screen.getByTestId("replay-step")).toHaveTextContent("Step one"));
    expect(screen.queryByText("Proceed")).toBeNull();
  });

  it("removes the previous step's outcome while the new state loads", async () => {
    vi.spyOn(daemon, "call").mockImplementation(async op => {
      if (op.op === "activity_replay") return { steps: [event, { ...event, seq: 2, id: "two", title: "Next step starts" }] };
      if (op.op === "activity_replay_state" && op.seq === "1") return { run: { id: "run", status: "Stopped" } };
      return new Promise(() => {});
    });
    render(ActivityReplay, { props });
    await screen.findByText("Stopped by you", { selector: ".chip" });
    await fireEvent.click(screen.getByRole("button", { name: "Next step" }));
    expect(screen.getByTestId("replay-step")).toHaveTextContent("Next step starts");
    expect(screen.getByText("Loading activity…")).toBeInTheDocument();
    expect(screen.queryByText("Stopped by you")).toBeNull();
  });
});

it("opens the decision referenced by an activity row and shows the approval details that were recorded", async () => {
  const decision = { id: "decision", projectId: "project", title: "Review", summary: "", url: "", status: "decided",
    at: 1, severity: "normal", options: [], myVote: null, lockedOption: null } as const;
  daemon.state.decisions = [{ ...decision, options: [] }];
  const activity = { ...event, category: "approval", tamma_decided: true, decision: {
    id: "decision", action: "Edit source", reason: "Requested", answered_by: "Reviewer", outcome: "Allowed",
    choice: "Proceed", action_level: 101, automation_level: 75, shape: "File edit", scope: "release",
    cost: "Low", parts: ["manifest", "notes"],
  } };
  vi.spyOn(daemon, "call").mockResolvedValue({ items: [activity] });
  render(ActivityView);
  await fireEvent.click(await screen.findByRole("button", { name: "Step one" }));
  const details = screen.getByTestId("activity-details");
  for (const label of ["Edit source", "Requested", "Reviewer", "Allowed", "Proceed", "Always needs your approval",
    "75", "File edit", "release", "Low", "manifest", "notes"]) {
    expect(details).toHaveTextContent(label);
  }
  await fireEvent.click(screen.getByRole("button", { name: "Open decision" }));
  expect([ui.focusDecision, ui.rightTab, ui.showRight]).toEqual(["decision", "lawh", true]);
});

it("renders the selected request's completion stamp in its timeline and in its replay", async () => {
  const finished = { ...event, done_stamp: true, category: "completion" };
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "activity_list") return { items: [finished] };
    if (op.op === "activity_replay") return { steps: [finished] };
    return { run: { id: "run", status: "done" } };
  });
  render(ActivityView);
  await fireEvent.click(await screen.findByRole("button", { name: "Step one" }));
  expect(screen.getByTestId("activity-list")).toContainElement(screen.getByTestId("tam-stamp"));
  await fireEvent.click(screen.getByRole("button", { name: "Replay work" }));
  expect(await screen.findByTestId("replay-step")).toContainElement(screen.getByTestId("tam-stamp"));
  expect(screen.getByTestId("tam-stamp")).toHaveAttribute("data-motion", "static");
});

it("replaces the live page after the daemon resets its forward cursor", async () => {
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  daemon.state.lastSeq = "1";
  let listed = false;
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "activity_updates") return { reset: true };
    const page = { head: listed ? "3" : "1", items: [{ ...event, title: listed ? "Restored timeline" : "Before reset" }] };
    listed = true;
    return page;
  });
  render(ActivityView);
  expect(await screen.findByRole("button", { name: "Before reset" })).toBeInTheDocument();
  daemon.state.lastSeq = "3";
  expect(await screen.findByRole("button", { name: "Restored timeline" })).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Before reset" })).toBeNull();
});
