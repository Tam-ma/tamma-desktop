/**
 * A start waiting on the person is where the person looks, and a turn that started nothing
 * says so. Replays the v0.1.43 benchmark run `roombook-move` (s1, orch-claude-opus-5-5,
 * 2026-12-06T03:11): every start proposal sat above Tamma's next long reply as a muted line,
 * the Decisions pane said "No decision is waiting.", and nothing ever started.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { itemAwaitsPerson, orderForPerson } from "../../workflows/completion";
import RightPane from "../right/RightPane.svelte";

const ORC = "orc-01a24957-55c2-7371-9d9d-973a79392b48";
const LAST_PROPOSAL = "01a2495f-33d7-7423-ad29-75ffeef33b36";

let seq = 0;
function ev(type: string, payload: Record<string, unknown>, at: string): StoredEvent {
  seq += 1;
  return {
    seq: String(seq), event_id: `ev-roombook-${seq}`, type, schema_version: 1,
    recorded_at: at, correlation_id: `c-${seq}`, payload, tags: [],
  };
}

const orc = (text: string, at: string) => ev("ORC.MESSAGE.APPENDED", { author: "orc", projectId: "default", text }, at);
const user = (text: string, at: string) => ev("ORC.MESSAGE.SUBMITTED", { author: "user", projectId: "default", text }, at);
const proposal = (proposalId: string, at: string) =>
  ev("ORC.TOOL.APPROVAL_REQUIRED", {
    actionKey: "platform-task:workflow.control", flowKind: "adl.issue-to-pr", orcId: ORC,
    projectId: "default", proposalId, tool: "workflow.start",
  }, at);

/** The run's orchestrator events, in order (texts shortened). */
function benchmark(): StoredEvent[] {
  return [
    user("# Move a booking instead of cancelling and re-booking", "2026-12-06T03:13:10.095Z"),
    orc("Here's the request to start the work: Nothing has started yet.", "2026-12-06T03:14:42.042Z"),
    ev("ORC.TOOL.FAILED", {
      orcId: ORC, projectId: "default", tool: "workflow.start", code: "ORC.START.BAD_ARGUMENTS",
    }, "2026-12-06T03:14:42.044Z"),
    orc("Nothing has started. Here's the same request with that part fixed.", "2026-12-06T03:14:54.758Z"),
    proposal("01a24958-eebb-71d3-b20b-797bcc31d7aa", "2026-12-06T03:14:54.849Z"),
    orc("The request was accepted and is now waiting for your approval.", "2026-12-06T03:15:02.897Z"),
    user("For a recurring meeting, ask: this one or this and following.", "2026-12-06T03:16:43.058Z"),
    proposal("01a2495a-c226-761b-a548-574dac659c81", "2026-12-06T03:16:54.439Z"),
    orc("There are now two requests called Fix and merge. Approve only the newer one.", "2026-12-06T03:17:00.921Z"),
    user("Yes, go ahead and do it now.", "2026-12-06T03:21:33.603Z"),
    proposal(LAST_PROPOSAL, "2026-12-06T03:21:45.687Z"),
    orc("The work hasn't started yet. I'll tell you as soon as the work has actually started.", "2026-12-06T03:21:52.065Z"),
  ];
}

function reset(): void {
  seq = 0;
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.approvals = [];
  daemon.connection.phase = "connected";
  ui.setRightTab("lawh");
  i18n.setLocale("en");
}

beforeEach(() => {
  localStorage.clear();
  reset();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  reset();
});

describe("a start waiting on the person", () => {
  it("ends the thread, below Tamma's later reply, and only the newest one waits", () => {
    const state = initialDaemonState();
    const effects: Effect[] = [];
    applyStoredEvents(state, benchmark(), false, effects);
    const shown = orderForPerson(state.threads["default"]!, []);
    const last = shown.at(-1)!;
    expect(last).toMatchObject({ kind: "activity", proposalId: LAST_PROPOSAL, label: "Ready to start" });
    expect(itemAwaitsPerson(last)).toBe(true);
    // Tamma's reply that arrived after it sits above it.
    expect(shown.at(-2)).toMatchObject({ kind: "message", text: expect.stringContaining("I'll tell you as soon as") });
    // The older proposals were replaced: they no longer wait.
    const older = shown.filter((i) => i.kind === "activity" && i.label === "Superseded by a newer proposal");
    expect(older).toHaveLength(2);
    expect(shown.filter(itemAwaitsPerson)).toHaveLength(1);
    // It asks for the Decisions pane, like any decision.
    expect(effects).toContainEqual({ type: "attention", tab: "lawh" });
  });

  it("is listed under Decisions instead of 'No decision is waiting.'", async () => {
    applyStoredEvents(daemon.state, benchmark(), false, []);
    daemon.state.activeProjectId = "default";
    vi.spyOn(daemon, "refreshDecisions").mockResolvedValue([]);
    vi.spyOn(daemon, "refreshTasks").mockResolvedValue([]);
    vi.spyOn(daemon, "call").mockResolvedValue({
      proposal_id: LAST_PROPOSAL, project_id: "default", state: "recorded",
      flow_kind: "adl.issue-to-pr", flow_title: "Fix and merge",
      test_command: ["npm", "run", "test"], lint_command: ["npm", "run", "lint"],
    });
    render(RightPane);
    expect(screen.queryByText("No decision is waiting.")).toBeNull();
    expect(screen.getByTestId("right-pane-starts")).toBeInTheDocument();
    expect(screen.getByTestId("right-tab-lawh-count")).toHaveTextContent("1");
    expect(screen.getByTestId("orc-start-proposal")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByTestId("orc-row-action")).toBeEnabled());
    expect(screen.getByTestId("orc-row-action")).toHaveTextContent("Approve and start");
  });

  it("stops waiting once approved", () => {
    const state = initialDaemonState();
    applyStoredEvents(state, [
      ...benchmark(),
      ev("ORC.TOOL.COMPLETED", { projectId: "default", tool: "workflow.start", proposalId: LAST_PROPOSAL, workflowId: "wf-1" }, "2026-12-06T03:22:00Z"),
    ], false, []);
    expect(orderForPerson(state.threads["default"]!, []).filter(itemAwaitsPerson)).toEqual([]);
  });
});

describe("a turn that meant to start work and started none", () => {
  const notStarted = (code: string) => {
    const state = initialDaemonState();
    applyStoredEvents(state, [
      ev("ORC.WORK.NOT_STARTED", { orcId: ORC, projectId: "default", messageId: "m-1", code }, "2026-12-06T03:22:00Z"),
    ], false, []);
    return state.threads["default"]!.at(-1)!;
  };

  it("says a refused start changed nothing", () => {
    expect(notStarted("refused")).toMatchObject({
      kind: "activity", label: "The work has not started", proposalId: null,
      details: [expect.stringContaining("the start was refused")],
    });
  });

  it("says a promised start was never sent", () => {
    expect(notStarted("not_called")).toMatchObject({
      label: "The work has not started",
      details: [expect.stringContaining("it never sent the start")],
    });
  });

  it("keeps only the plain line for a code it does not know", () => {
    expect(notStarted("later_code")).toMatchObject({ label: "The work has not started", details: [] });
  });
});

describe("a run's origin", () => {
  it("is kept from the run events, and an unknown one is ignored", () => {
    const state = initialDaemonState();
    applyStoredEvents(state, [
      ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-h", project_id: "default", definition_id: "repo-hygiene", origin: "project_added" }, "2026-12-06T03:12:09.483Z"),
      ev("WORKFLOW.RUN.COMPLETED", { workflow_id: "wf-h", project_id: "default", status: "completed" }, "2026-12-06T03:12:09.552Z"),
      ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-x", project_id: "default", origin: "somewhere" }, "2026-12-06T03:13:00Z"),
      ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-o", project_id: "default", origin: "orchestrator" }, "2026-12-06T03:14:00Z"),
    ], false, []);
    expect(state.workflowRuns["wf-h"]?.origin).toBe("project_added");
    expect(state.workflowRuns["wf-x"]?.origin).toBeUndefined();
    expect(state.workflowRuns["wf-o"]?.origin).toBe("orchestrator");
  });
});
