import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { StoredEvent } from "../ipc/types";
import { tammaAi } from "../brain/brain.svelte";
import { ar } from "../i18n/catalog.ar";
import { en } from "../i18n/catalog.en";
import { i18n } from "../i18n/i18n.svelte";
import { DemoTransport } from "../../test/fixtures/demo-transport";
import OrcRow from "../components/canvas/OrcRow.svelte";
import DecisionCard from "../components/lawh/DecisionCard.svelte";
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
    expect(stagesEl).toHaveTextContent("Needs your decision");
    expect(stagesEl).toHaveTextContent("Research · Done");
    expect(stagesEl).toHaveTextContent("Plan · Waiting");
  });

  it("words why Tamma AI escalated a run from its reason code, in the person's language", () => {
    const escalated = (workflow: string, reasonCode: string) => [
      ev("WORKFLOW.RUN.STARTED", { workflow_id: workflow, definition_id: "tamma-ai.issue-to-pr", status: "running", project_id: "proj-1" }),
      ev("WORKFLOW.RUN.ESCALATED", {
        workflow_id: workflow,
        definition_id: "tamma-ai.issue-to-pr",
        status: "escalated",
        project_id: "proj-1",
        stage_id: "issue-to-pr",
        source: "tamma_ai",
        run_id: `run-${workflow}`,
        reason_code: reasonCode,
      }),
    ];
    const reason = (workflow: string) => daemon.state.workflowRuns[workflow]?.reason;
    for (const [code, key] of [
      ["history_incomplete", "tammaAi.escalated.historyIncomplete"],
      ["resume_tries_spent", "tammaAi.escalated.resumeTriesSpent"],
      ["resume_failed_here", "tammaAi.escalated.resumeFailedHere"],
      ["resume_refused", "tammaAi.escalated.resumeRefused"],
      ["ended_on_cell", "tammaAi.escalated.endedOnCell"],
      ["kept_delivery_unusable", "tammaAi.escalated.keptDeliveryUnusable"],
      ["run_token_not_kept", "tammaAi.escalated.runTokenNotKept"],
    ] as const) {
      try {
        i18n.setLocale("en");
        applyStoredEvents(daemon.state, escalated(`wf-en-${code}`, code), false, []);
        i18n.setExperimental(["arabic"]);
        i18n.setLocale("ar");
        applyStoredEvents(daemon.state, escalated(`wf-ar-${code}`, code), false, []);
      } finally {
        i18n.setLocale("en");
        i18n.setExperimental([]);
      }
      expect(reason(`wf-en-${code}`)).toBe(en[key]);
      expect(reason(`wf-ar-${code}`)).toBe(ar[key]);
    }
    // A code with no words of its own is never shown as it is.
    applyStoredEvents(daemon.state, escalated("wf-other", "some_new_code"), false, []);
    expect(reason("wf-other")).toBeUndefined();
  });
});

describe("Escalated workflow resume path (local and Tamma AI)", () => {
  it("shows why a plan needs a decision and loads open review issues from the task inbox", async () => {
    const title = "Escalated: Plan (ReviewUndecidable)";
    const summary = "Stage plan stopped with ReviewUndecidable; request a revision or reject.";
    const evidence = { valid_reviews: 0, reviewers: 2 };
    const effects: Effect[] = [];
    applyStoredEvents(daemon.state, [ev("LAWH.DECISION.PUBLISHED", {
      decisionId: "task-plan",
      projectId: "p1",
      workflowId: "wf-plan",
      source: "task",
      taskKind: "escalation",
      title,
      summary,
      subject: { kind: "lifecycle", evidence },
      options: [{ id: "request_revision", label: "Request revision" }, { id: "reject", label: "Reject" }],
    })], false, effects);
    expect(effects).toContainEqual({ type: "tasks.refreshEscalations", workflowIds: ["wf-plan"] });
    const request = vi.spyOn(daemon, "request").mockResolvedValue({
      tasks: [{
        task_id: "task-plan",
        kind: "escalation",
        title,
        summary,
        reason: "ReviewUndecidable",
        subject: { kind: "lifecycle", evidence: { ...evidence, open_disagreement: "Reviewers disagree on the source of exchange rates." } },
      }],
    });
    await daemon.refreshTasks({ state: "pending", workflowId: "wf-plan" });
    expect(request).toHaveBeenCalledWith("daemon_call", expect.objectContaining({
      op: expect.objectContaining({ op: "task_inbox", workflow_id: "wf-plan" }),
    }));
    const { container } = render(DecisionCard, { props: { decision: daemon.state.decisions[0]! } });
    expect(screen.getByRole("heading", { name: "Plan needs your decision" })).toBeInTheDocument();
    expect(screen.getByTestId("decision-escalation-summary")).toHaveTextContent("Usable reviews received — 0 of 2");
    expect(screen.getByTestId("decision-escalation-issues")).toHaveTextContent("Reviewers disagree on the source of exchange rates.");
    expect(container).not.toHaveTextContent("ReviewUndecidable");
  });

  it("submits a person's reply to an escalated stage through task.respond", async () => {
    applyStoredEvents(daemon.state, [ev("LAWH.DECISION.PUBLISHED", {
      decisionId: "task-answer",
      projectId: "p1",
      workflowId: "wf-plan",
      source: "task",
      taskKind: "escalation",
      revision: 2,
      title: "Plan needs your answer",
      summary: "Stage plan asks: Which source gives the exchange rates? Answer it to run the stage again, or reject.",
      subject: { kind: "lifecycle", evidence: { question: "Which source gives the exchange rates?" } },
      options: [{ id: "request_revision", label: "Request revision" }, { id: "reject", label: "Reject" }],
    })], false, []);
    const request = vi.spyOn(daemon, "request").mockResolvedValue({ task: null });
    render(DecisionCard, { props: { decision: daemon.state.decisions[0]! } });
    expect(screen.getByTestId("decision-escalation-summary")).toHaveTextContent("Which source gives the exchange rates?");
    await fireEvent.click(screen.getByRole("button", { name: "Reply and continue" }));
    const submit = screen.getByRole("button", { name: "Send reply" });
    expect(submit).toBeDisabled();
    await fireEvent.input(screen.getByRole("textbox", { name: "Your reply" }), { target: { value: "Use the central bank feed." } });
    await fireEvent.click(submit);
    await waitFor(() => expect(request).toHaveBeenCalledWith("daemon_call", expect.objectContaining({
      op: expect.objectContaining({
        op: "task_respond",
        task_id: "task-answer",
        response: "request_revision",
        feedback: "Use the central bank feed.",
      }),
    })));
  });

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

  it("shows decision guidance for Tamma AI requests without server calls", async () => {
    await daemon.start(new DemoTransport({ replyDelayMs: 0 }));
    const spy = vi.spyOn(daemon, "request");

    // Calling resumeEscalatedRun on a Tamma AI run makes zero server calls.
    const res = await resumeEscalatedRun({ kind: "tamma_ai", runId: "run-esc-9" });
    expect(res.supported).toBe(false);
    expect(res.state).toBe("unsupported");
    expect(res.reason).toContain("This request needs your input.");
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
          label: "Tamma AI started work",
          projectId: "proj-1",
          proposalId: null,
          details: [],
          runId: "wf-cloud-esc",
        },
      },
    });
    expect(screen.getByTestId("activity-run-state")).toHaveTextContent("Needs your decision");
    expect(screen.getByTestId("tamma-ai-escalated-notice")).toHaveTextContent("This request needs your input.");
  });
});
