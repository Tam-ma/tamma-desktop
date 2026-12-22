import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { flushSync } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ActivityReplay from "./ActivityReplay.svelte";
import ActivityView from "./ActivityView.svelte";
import CheckpointsPanel from "../components/right/CheckpointsPanel.svelte";
import type { DaemonOp } from "../ipc/daemon-ops";
import { daemon } from "../stores/daemon.svelte";
import { initialDaemonState } from "../stores/reducer";
import { ui } from "../stores/ui.svelte";

function raw(seq: string, title: string, extra: Record<string, unknown> = {}) {
  return {
    id: `event-${seq}`,
    seq,
    at: `2026-01-01T00:00:0${seq}Z`,
    project_id: "p1",
    run_id: "r1",
    agent_id: "orchestrator",
    agent_label: "Tamma",
    category: "run",
    title,
    tamma_decided: false,
    done_stamp: false,
    link: { kind: "run", run_id: "r1" },
    ...extra,
  };
}

function page(items: unknown[], head = "2") {
  return {
    items,
    has_more: false,
    next_before_seq: null,
    head,
    facets: {
      runs: [{ id: "r1", label: "Run r1" }],
      agents: [{ id: "orchestrator", label: "Tamma" }],
    },
  };
}

describe("Activity view", () => {
  beforeEach(() => {
    daemon.state = initialDaemonState();
    daemon.state.projects = [{
      registered: true,
      id: "p1",
      name: "Project",
      scratch: false,
      branch: null,
      pr: null,
      status: "idle",
      currentTask: "",
      activeSubThreads: 0,
      pendingDecisions: 0,
      completed: false,
    }];
    daemon.state.activeProjectId = "p1";
    daemon.state.live = { state: "connected", daemon: null, reason: null };
    daemon.state.lastSeq = "2";
    daemon.connection.phase = "connected";
    ui.closeView();
    ui.focusCheckpoint = null;
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it("renders safe decision metadata, filters through IPC, and never echoes a secret marker", async () => {
    const marker = "sk_test_FAKE_ACTIVITY_MARKER_NEVER_RENDER";
    const call = vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
      if (op.op !== "activity_list") throw new Error("unexpected read");
      return page([
        raw("2", "Tamma decided: Accept plan", {
          category: "decision",
          tamma_decided: true,
          decision: {
            id: "a1",
            action: "Accept plan",
            action_level: 80,
            automation_level: 85,
            choice: "Accept",
            reason: "within your automation level 85",
            answered_by: "Tamma automatically",
            outcome: "Proceed",
          },
          secret_value: marker,
          payload: { credential: marker },
        }),
        raw("1", "Run started"),
      ]);
    });
    render(ActivityView);
    const decision = await screen.findByRole("button", { name: /Tamma decided: Accept plan/ });
    expect(screen.getByRole("combobox", { name: "Filter by request" })).toHaveTextContent("Request r1");
    expect(document.body.textContent).not.toContain(marker);
    await fireEvent.click(decision);
    expect(screen.getByTestId("activity-details")).toHaveTextContent("within your automation level 85");
    expect(screen.getByTestId("activity-details")).toHaveTextContent("Tamma automatically");
    expect(screen.getByTestId("activity-details")).toHaveTextContent("Action level");

    await fireEvent.change(screen.getByTestId("activity-kind-filter"), { target: { value: "errors" } });
    await waitFor(() => expect(call).toHaveBeenCalledWith(expect.objectContaining({ op: "activity_list", kind: "errors" })));
    await fireEvent.click(screen.getByTestId("activity-tamma-filter"));
    await waitFor(() => expect(call).toHaveBeenCalledWith(expect.objectContaining({ op: "activity_list", only_tamma: true })));
  });

  it("prepends new activity from the forward live cursor exactly once", async () => {
    const call = vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
      if (op.op === "activity_list") return page([raw("1", "Run started")], "1");
      if (op.op === "activity_updates") {
        expect(op.after_seq).toBe("1");
        return {
          items: [raw("2", "Tamma replied", { category: "message", run_id: null, link: null })],
          has_more: false,
          next_after_seq: "2",
          facets: { runs: [], agents: [] },
        };
      }
      throw new Error("unexpected read");
    });
    render(ActivityView);
    await screen.findByText("Work started");
    daemon.state.lastSeq = "2";
    flushSync();
    await screen.findByText("Tamma replied");
    expect(screen.getAllByTestId("activity-list")[0]?.querySelectorAll("[data-activity-id]")).toHaveLength(2);
    flushSync();
    await waitFor(() => expect(call.mock.calls.filter(([op]) => op.op === "activity_updates")).toHaveLength(1));
  });

  it("drops an older page that resolves after a same-filter refresh", async () => {
    let resolveStale!: (value: unknown) => void;
    const stale = new Promise((resolve) => { resolveStale = resolve; });
    const olderPage = (items: unknown[], next: string | null) => ({
      ...page(items, "6"),
      has_more: next !== null,
      next_before_seq: next,
    });
    const call = vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
      if (op.op !== "activity_list") throw new Error("unexpected read");
      if (op.before_seq === "3") return stale;
      if (op.before_seq === "5") return olderPage([raw("4", "four"), raw("3", "three")], "3");
      return olderPage([raw("6", "six"), raw("5", "five")], "5");
    });
    render(ActivityView);
    await screen.findByText("six");
    await fireEvent.click(screen.getByTestId("activity-load-older"));
    await screen.findByText("four");
    await fireEvent.click(screen.getByTestId("activity-load-older"));
    await waitFor(() => expect(call).toHaveBeenCalledWith(expect.objectContaining({ before_seq: "3" })));

    await fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(call.mock.calls.filter(([op]) => op.op === "activity_list" && op.before_seq === undefined)).toHaveLength(2));
    resolveStale(olderPage([raw("2", "two"), raw("1", "one")], null));
    await waitFor(() => expect(screen.queryByText("two")).toBeNull());
    expect(screen.queryByText("one")).toBeNull();

    await fireEvent.click(screen.getByTestId("activity-load-older"));
    await screen.findByText("four");
    expect(call.mock.calls.filter(([op]) => op.op === "activity_list" && op.before_seq === "5")).toHaveLength(2);
  });

  it("consumes checkpoint focus instead of snapping back after later updates", async () => {
    daemon.state.checkpoints = [
      { projectId: "p1", id: "cp1", worktreeId: "w1", turnId: "t1", state: "sealed", at: 1, label: "Turn one", attributionClean: true },
      { projectId: "p1", id: "cp2", worktreeId: "w1", turnId: "t2", state: "sealed", at: 2, label: "Turn two", attributionClean: true },
    ];
    ui.focusCheckpoint = "cp1";
    ui.focusCheckpointRequest = 1;
    vi.spyOn(daemon, "request").mockResolvedValue({
      files: [], worktrees: [], total_files: 0, next_cursor: null,
      attribution: { status: "clean", reasons: [] },
    });
    render(CheckpointsPanel, { props: { focusId: "cp1", focusRequest: 1 } });
    await waitFor(() => expect(ui.focusCheckpoint).toBeNull());
    const second = screen.getByRole("button", { name: /Turn two/ });
    await fireEvent.click(second);
    await waitFor(() => expect(second).toHaveAttribute("aria-pressed", "true"));

    daemon.state.checkpoints.push({ projectId: "p1", id: "cp3", worktreeId: "w1", turnId: "t3", state: "sealed", at: 3, label: "Turn three", attributionClean: true });
    flushSync();
    await waitFor(() => expect(second).toHaveAttribute("aria-pressed", "true"));
    expect(screen.getByRole("button", { name: /Turn one/ })).toHaveAttribute("aria-pressed", "false");
  });

  it("replays a run step by step with read-only historical state", async () => {
    const call = vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
      if (op.op === "activity_replay") return { steps: [raw("1", "Run started"), raw("2", "Tamma replied", { category: "message" })], truncated: false };
      if (op.op === "activity_replay_state") {
        expect(op.project_id).toBe("p1");
        return { seq: op.seq, run: { id: "r1", status: op.seq === "1" ? "Failed" : "Stopped", stage: op.seq === "1" ? "Plan" : "Implementation" } };
      }
      throw new Error("unexpected read");
    });
    render(ActivityReplay, { props: { projectId: "p1", runId: "r1", onClose: () => {} } });
    await screen.findByText("Work started");
    expect(screen.getByTestId("replay-position")).toHaveTextContent("Step 1 of 2");
    expect(screen.getByText("Needs attention", { selector: "span.font-medium" }).parentElement).toHaveTextContent("Needs attention · Plan");
    expect(screen.getByText("Read-only replay. Nothing here can change files or run actions.")).toBeInTheDocument();
    await fireEvent.click(screen.getByRole("button", { name: "Next step" }));
    await screen.findByText("Tamma replied");
    await waitFor(() => expect(call).toHaveBeenCalledWith({ op: "activity_replay_state", project_id: "p1", run_id: "r1", seq: "2" }));
    expect(screen.getByTestId("replay-position")).toHaveTextContent("Step 2 of 2");
    expect((await screen.findByText("Stopped by you", { selector: "span.font-medium" })).parentElement).toHaveTextContent("Stopped by you · Implementation");
    expect(call.mock.calls.every(([op]) => ["activity_replay", "activity_replay_state"].includes(op.op))).toBe(true);
  });
});
