import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { StoredEvent } from "../ipc/types";
import { tammaAi } from "../brain/brain.svelte";
import { i18n } from "../i18n/i18n.svelte";
import { DemoTransport } from "../../test/fixtures/demo-transport";
import OrcRow from "../components/canvas/OrcRow.svelte";
import { resumeEscalatedRun } from "../workflows/resume";
import { daemon } from "./daemon.svelte";
import { applyStoredEvents, PROJECTED_TYPES } from "./projection";
import { initialDaemonState, type Effect } from "./reducer";

afterEach(() => {
  cleanup();
  daemon.stop();
  tammaAi.reset();
  Object.assign(daemon.state, initialDaemonState());
  i18n.setLocale("en");
  vi.restoreAllMocks();
});

let seq = 0;
function ev(type: string, payload: Record<string, unknown>): StoredEvent {
  seq += 1;
  return {
    seq: String(seq),
    event_id: `ev-${seq}`,
    type,
    schema_version: 1,
    recorded_at: "2026-11-30T10:00:00Z",
    correlation_id: "wf-1",
    payload,
    tags: [],
  };
}

describe("WORKFLOW.RUN.* and WORKFLOW.STAGE.* projection", () => {
  it("subscribes to workflow run and stage events in PROJECTED_TYPES", () => {
    for (const ty of [
      "WORKFLOW.RUN.STARTED",
      "WORKFLOW.RUN.WAITING",
      "WORKFLOW.RUN.ESCALATED",
      "WORKFLOW.RUN.RESUMED",
      "WORKFLOW.RUN.COMPLETED",
      "WORKFLOW.RUN.FAILED",
      "WORKFLOW.RUN.CANCELLED",
      "WORKFLOW.RUN.REJECTED",
      "WORKFLOW.STAGE.COMPLETED",
      "WORKFLOW.STAGE.FAILED",
    ]) {
      expect(PROJECTED_TYPES).toContain(ty);
    }
  });

  it("projects workflow run and stage lifecycle into project status and dock sub-threads", () => {
    seq = 0;
    const state = initialDaemonState();
    const effects: Effect[] = [];
    applyStoredEvents(state, [], true, effects);

    applyStoredEvents(
      state,
      [
        ev("WORKFLOW.RUN.STARTED", {
          workflow_id: "wf-1",
          status: "running",
          definition_id: "adl.issue-to-pr",
          issue_id: "ISSUE-9",
          project_id: "proj-1",
          generation: 1,
          stages: 9,
        }),
        ev("WORKFLOW.STAGE.COMPLETED", {
          workflow_id: "wf-1",
          status: "running",
          definition_id: "adl.issue-to-pr",
          issue_id: "ISSUE-9",
          project_id: "proj-1",
          generation: 1,
          stage_id: "research",
          stage_index: 0,
        }),
        ev("WORKFLOW.RUN.WAITING", {
          workflow_id: "wf-1",
          status: "waiting",
          definition_id: "adl.issue-to-pr",
          issue_id: "ISSUE-9",
          project_id: "proj-1",
          generation: 1,
          stage_id: "plan",
          bookmark_id: "bm-1",
          gate: "acceptance",
        }),
      ],
      false,
      effects,
    );

    const project = state.projects.find((p) => p.id === "proj-1");
    expect(project?.status).toBe("waiting_decision");
    const research = state.subThreads.find((s) => s.id === "wf-1:research");
    expect(research).toMatchObject({ workflowId: "wf-1", workflowStage: true, status: "done", title: "Research" });
    const plan = state.subThreads.find((s) => s.id === "wf-1:plan");
    expect(plan).toMatchObject({ workflowId: "wf-1", workflowStage: true, status: "waiting", title: "Plan" });

    // Resuming clears waiting/error and marks the stage running again.
    applyStoredEvents(
      state,
      [
        ev("WORKFLOW.STAGE.FAILED", {
          workflow_id: "wf-1",
          status: "failed",
          definition_id: "adl.issue-to-pr",
          issue_id: "ISSUE-9",
          project_id: "proj-1",
          generation: 1,
          stage_id: "plan",
          failure: { code: "STAGE.FAIL", message: "Plan failed", details: {} },
        }),
        ev("WORKFLOW.RUN.RESUMED", {
          workflow_id: "wf-1",
          status: "running",
          definition_id: "adl.issue-to-pr",
          issue_id: "ISSUE-9",
          project_id: "proj-1",
          generation: 1,
          stage_id: "plan",
          resumed_by: "you",
        }),
      ],
      false,
      effects,
    );
    expect(state.subThreads.find((s) => s.id === "wf-1:plan")?.status).toBe("running");
    expect(state.subThreads.find((s) => s.id === "wf-1:plan")?.failure).toBeUndefined();
    expect(state.projects.find((p) => p.id === "proj-1")?.status).toBe("running");

    // Completion marks project idle and active stages done.
    applyStoredEvents(
      state,
      [
        ev("WORKFLOW.RUN.COMPLETED", {
          workflow_id: "wf-1",
          status: "completed",
          definition_id: "adl.issue-to-pr",
          issue_id: "ISSUE-9",
          project_id: "proj-1",
          generation: 1,
          accepted: 2,
        }),
      ],
      false,
      effects,
    );
    expect(state.projects.find((p) => p.id === "proj-1")?.status).toBe("idle");
    expect(state.subThreads.find((s) => s.id === "wf-1:plan")?.status).toBe("done");
  });

  it("projects WORKFLOW.RUN.ESCALATED into Needs-you state and renders stages in OrcRow", () => {
    seq = 0;
    const fx: Effect[] = [];
    applyStoredEvents(
      daemon.state,
      [
        ev("WORKFLOW.RUN.STARTED", { workflow_id: "wf-esc", status: "running", project_id: "proj-1" }),
        ev("WORKFLOW.STAGE.COMPLETED", { workflow_id: "wf-esc", status: "running", project_id: "proj-1", stage_id: "research", stage_index: 0 }),
        ev("WORKFLOW.RUN.ESCALATED", { workflow_id: "wf-esc", status: "escalated", project_id: "proj-1", stage_id: "plan", task_id: "task-2", reason: "Second look" }),
      ],
      false,
      fx,
    );
    expect(daemon.state.workflowRuns["wf-esc"]?.status).toBe("escalated");
    expect(daemon.state.projects.find((p) => p.id === "proj-1")?.currentTask).toBe("Needs you · Plan");
    expect(fx).toContainEqual({ type: "attention", tab: "lawh" });

    render(OrcRow, {
      props: {
        item: {
          kind: "activity",
          id: "act-1",
          at: Date.now(),
          label: "Tamma started work",
          projectId: "proj-1",
          proposalId: null,
          details: [],
          runId: "wf-esc",
        },
      },
    });
    const stagesEl = screen.getByTestId("activity-run-stages");
    expect(stagesEl).toHaveTextContent("Needs you");
    expect(stagesEl).toHaveTextContent("Research · done");
    expect(stagesEl).toHaveTextContent("Plan · waiting");
  });
});

describe("Escalated workflow resume path (local and Tamma AI)", () => {
  it("resumes local escalated workflows via the single resumeEscalatedRun function", async () => {
    await daemon.start(new DemoTransport({ replyDelayMs: 0 }));
    daemon.state.decisions = [
      {
        id: "task-esc-1",
        projectId: "p1",
        title: "Needs you: Accept the plan",
        summary: "Escalated for your decision.",
        url: "",
        status: "pending",
        at: Date.now(),
        severity: "always_escalate",
        options: [
          { id: "accept", label: "Accept", votes: 0, recommended: true },
          { id: "reject", label: "Reject", votes: 0, recommended: false },
        ],
        myVote: null,
        lockedOption: null,
        source: "task",
        taskKind: "acceptance",
        taskRevision: 1,
        workflowId: "wf-1",
        escalated: true,
      },
    ];
    const res = await resumeEscalatedRun({ kind: "local", decisionId: "task-esc-1", optionId: "accept" });
    expect(res.supported).toBe(true);
    expect(res.state).toBe("committed");
    expect(res.settled).toBe(true);
  });

  it("shows Needs you state and plain unavailable notice for Tamma AI escalated runs without server calls", async () => {
    await daemon.start(new DemoTransport({ replyDelayMs: 0 }));
    const spy = vi.spyOn(daemon, "request");

    // Calling resumeEscalatedRun on a Tamma AI run makes zero server calls.
    const res = await resumeEscalatedRun({ kind: "tamma_ai", runId: "run-esc-9" });
    expect(res.supported).toBe(false);
    expect(res.state).toBe("unsupported");
    expect(res.reason).toContain("not available yet");
    expect(spy).not.toHaveBeenCalled();

    seq = 0;
    const fx: Effect[] = [];
    applyStoredEvents(
      daemon.state,
      [
        ev("WORKFLOW.RUN.STARTED", {
          workflow_id: "wf-cloud-esc",
          definition_id: "tamma-ai.issue-to-pr",
          status: "running",
          project_id: "proj-1",
        }),
        ev("WORKFLOW.RUN.ESCALATED", {
          workflow_id: "wf-cloud-esc",
          definition_id: "tamma-ai.issue-to-pr",
          status: "escalated",
          project_id: "proj-1",
          stage_id: "issue-to-pr",
          source: "tamma_ai",
          run_id: "run-esc-9",
        }),
      ],
      false,
      fx,
    );

    render(OrcRow, {
      props: {
        item: {
          kind: "activity",
          id: "act-cloud-1",
          at: Date.now(),
          label: "Tamma AI run started",
          projectId: "proj-1",
          proposalId: null,
          details: [],
          runId: "wf-cloud-esc",
        },
      },
    });
    expect(screen.getByTestId("activity-run-state")).toHaveTextContent("Needs you");
    expect(screen.getByTestId("tamma-ai-escalated-notice")).toHaveTextContent("not available yet");
  });
});
