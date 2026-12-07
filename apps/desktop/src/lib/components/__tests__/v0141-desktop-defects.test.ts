/**
 * Regression suite for v0.1.40 gridcalc-sort desktop UI & store defects (Defects 1, 3, 4, 5, 6, 7).
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { createRawSnippet, flushSync, tick } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { devruns, normalizeRun } from "../../devruns/devruns.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import type { LawhDecision, Project, RunCompletionItem, StoredEvent } from "../../ipc/types";
import { isOpaqueId } from "../../lawh/document-view";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents, plainDecisionSummary, plainDecisionTitle, pushThread } from "../../stores/projection";
import { applyBatch, initialDaemonState, type Effect } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import ApprovalCard from "../canvas/ApprovalCard.svelte";
import DevRunCard from "../canvas/DevRunCard.svelte";
import RunCompletionCard from "../canvas/RunCompletionCard.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";
import LeftNav from "../nav/LeftNav.svelte";
import VirtualStream from "../primitives/VirtualStream.svelte";
import PrPanel from "../right/PrPanel.svelte";
import RightPane from "../right/RightPane.svelte";
import StatusBar from "../status/StatusBar.svelte";
import ReadingRoom from "../views/ReadingRoom.svelte";

let seqNo = 0;
function storedEv(type: string, payload: Record<string, unknown>, tags: { key: string; value: string }[] = []): StoredEvent {
  seqNo += 1;
  return {
    seq: String(seqNo),
    event_id: `ev-v0141-${seqNo}`,
    type,
    schema_version: 1,
    recorded_at: "2026-12-05T00:00:00Z",
    correlation_id: `corr-${seqNo}`,
    payload,
    tags,
  };
}

function makeProject(id = "gridcalc", name = "gridcalc-sort"): Project {
  return {
    id,
    name,
    scratch: false,
    branch: "main",
    pr: null,
    status: "running",
    currentTask: "Implement sort",
    activeSubThreads: 0,
    pendingDecisions: 0,
    completed: false,
  };
}

function resetAll(): void {
  seqNo = 0;
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.approvals = [];
  daemon.liveChildren = [];
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  devruns.reset();
  ui.view = "orc";
  ui.focusDecision = null;
  ui.setRightTab("lawh");
  i18n.setExperimental([]);
  i18n.setLocale("en");
}

beforeEach(() => {
  localStorage.clear();
  resetAll();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  resetAll();
});

describe("Defect 1: RunCompletionCard address_review and DecisionCard not_done copy", () => {
  it("submits request_revision on the pending not_done task when clicking Address 2 review comments instead of sendOrc", async () => {
    daemon.state.projects = [makeProject("gridcalc", "gridcalc-sort")];
    daemon.state.activeProjectId = "gridcalc";
    const notDoneTask: LawhDecision = {
      id: "task-not-done-review",
      projectId: "gridcalc",
      workflowId: "wf-gridcalc",
      title: "Not done: review",
      summary: "2 review comments still need a response.",
      url: "",
      status: "pending",
      at: 1000,
      severity: "normal",
      source: "task",
      taskKind: "acceptance",
      taskRevision: 1,
      notDone: true,
      options: [{ id: "request_revision", label: "Check again", votes: 0, recommended: true }],
      myVote: null,
      lockedOption: null,
    };
    daemon.state.decisions = [notDoneTask];

    const completion: RunCompletionItem = {
      kind: "completion",
      id: "comp-wf-gridcalc",
      workflowId: "wf-gridcalc",
      projectId: "gridcalc",
      at: 2000,
      verdict: "not_finished",
      checks: [{ id: "review", ok: false, reason: "2 review comments still need a response." }],
      askedItems: [{ text: "Add sort command", done: false }],
      summary: "2 review comments still need a response.",
      nextStep: { label: "Address 2 review comments", action: "address_review" },
    };

    const answerSpy = vi.spyOn(daemon, "answerDecision").mockResolvedValue({ state: "committed", settled: true });
    const sendOrcSpy = vi.spyOn(daemon, "sendOrc").mockResolvedValue(null);

    render(RunCompletionCard, { props: { completion } });
    await userEvent.click(screen.getByRole("button", { name: "Address 2 review comments" }));

    expect(answerSpy).toHaveBeenCalledWith("task-not-done-review", "request_revision");
    expect(sendOrcSpy).not.toHaveBeenCalled();
  });

  it("shows optional non-misleading steering note copy when clicking Check again on a not_done DecisionCard", async () => {
    const notDoneTask: LawhDecision = {
      id: "task-not-done-copy",
      projectId: "gridcalc",
      workflowId: "wf-gridcalc",
      title: "Not done: review",
      summary: "2 review comments still need a response.",
      url: "",
      status: "pending",
      at: 1000,
      severity: "normal",
      source: "task",
      taskKind: "acceptance",
      taskRevision: 1,
      notDone: true,
      options: [{ id: "request_revision", label: "Check again", votes: 0, recommended: true }],
      myVote: null,
      lockedOption: null,
    };

    render(DecisionCard, { props: { decision: notDoneTask } });
    await userEvent.click(screen.getByRole("button", { name: "Check again" }));

    const confirmBox = screen.getByTestId("decision-confirm");
    expect(confirmBox.textContent).not.toContain("What should change?");
    const textarea = screen.getByTestId("decision-feedback") as HTMLTextAreaElement;
    expect(textarea.placeholder).not.toContain("Describe the revision you want before submitting");
    expect(confirmBox.textContent?.toLowerCase()).toContain("optional");
    expect(screen.getByTestId("decision-confirm-submit")).toBeEnabled();
  });
});

describe("Defect 3: Clarification decisions missing questions initially", () => {
  it("triggers tasks.refresh when a clarification decision arrives without questions and renders a loading state instead of generic buttons", () => {
    const effects: Effect[] = [];
    applyStoredEvents(
      daemon.state,
      [
        storedEv("LAWH.DECISION.PUBLISHED", {
          decisionId: "task-clarify-empty",
          projectId: "gridcalc",
          workflowId: "wf-clarify",
          title: "Open points in the requirements",
          summary: "2 open question(s) block planning.",
          source: "task",
          taskKind: "clarification",
          revision: 1,
          subject: { kind: "document", id: "doc-1", revision: "0" },
          options: [
            { id: "accept", label: "Accept", votes: 0, recommended: true },
            { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
            { id: "reject", label: "Reject", votes: 0, recommended: false },
            { id: "escalate", label: "Escalate", votes: 0, recommended: false },
          ],
        }),
      ],
      false,
      effects,
    );

    expect(effects).toContainEqual({ type: "tasks.refresh", workflowIds: ["wf-clarify"] });

    const refreshSpy = vi.spyOn(daemon, "refreshTasks").mockResolvedValue([]);
    const decision = daemon.state.decisions.find((d) => d.id === "task-clarify-empty")!;
    render(DecisionCard, { props: { decision } });

    expect(screen.getByTestId("clarification-loading")).toBeInTheDocument();
    expect(screen.queryByTestId("decision-option-accept")).toBeNull();
    expect(screen.queryByTestId("decision-option-request_revision")).toBeNull();
    expect(screen.queryByTestId("decision-option-reject")).toBeNull();
    expect(screen.queryByTestId("decision-option-escalate")).toBeNull();
    expect(refreshSpy).toHaveBeenCalled();
  });

  it("refreshes workflow tasks alongside Lawh decisions when RightPane opens on the Decisions tab", async () => {
    const refreshDecisions = vi.spyOn(daemon, "refreshDecisions").mockResolvedValue([]);
    const refreshTasks = vi.spyOn(daemon, "refreshTasks").mockResolvedValue([]);
    ui.setRightTab("lawh");
    render(RightPane);
    await waitFor(() => expect(refreshDecisions).toHaveBeenCalled());
    await waitFor(() => expect(refreshTasks).toHaveBeenCalled());
  });
});

describe("Defect 4: Review request_changes Accept ambiguity and plan escalation contradiction", () => {
  it("does not highlight one-click Accept on request_changes review cards, warns before proceeding, and rewrites legacy generic summary", async () => {
    const reviewDecision: LawhDecision = {
      id: "task-review-req-changes",
      projectId: "gridcalc",
      workflowId: "wf-rev",
      title: "Review 1 of the change",
      summary: "Check the reviewer's verdict and decide whether work should continue.",
      url: "",
      status: "pending",
      at: 1000,
      severity: "normal",
      source: "task",
      taskKind: "acceptance",
      taskRevision: 1,
      documentId: "doc-rev-1",
      documentType: "review",
      documentBody: {
        verdict: "request_changes",
        summary: "Missing edge-case sort handling.",
        issues: [{ id: "i1", severity: "major", description: "Empty input crashes." }],
        subject: { kind: "diff", id: "wt-1", revision: "abc" },
      },
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
        { id: "reject", label: "Reject", votes: 0, recommended: false },
      ],
      myVote: null,
      lockedOption: null,
    };

    const rewritten = plainDecisionSummary(reviewDecision.summary, reviewDecision);
    expect(rewritten).not.toBe("Check the reviewer's verdict and decide whether work should continue.");
    expect(rewritten.toLowerCase()).toContain("requested changes");

    const answerSpy = vi.spyOn(daemon, "answerDecision").mockResolvedValue({ state: "committed", settled: true });
    render(DecisionCard, { props: { decision: reviewDecision } });

    const acceptBtn = screen.getByTestId("decision-option-accept");
    const reviseBtn = screen.getByTestId("decision-option-request_revision");
    expect(acceptBtn.className).not.toContain("btn-primary");
    expect(acceptBtn.textContent?.toLowerCase()).toContain("accept anyway");
    expect(reviseBtn.className).toContain("btn-primary");

    // Clicking Accept does NOT submit in one click — it shows a confirmation warning first.
    await userEvent.click(acceptBtn);
    expect(answerSpy).not.toHaveBeenCalled();
    const confirmBox = screen.getByTestId("decision-confirm");
    expect(confirmBox).toHaveTextContent(/requested changes/i);
    expect(confirmBox).toHaveTextContent(/1 open issue/i);
  });

  it("does not highlight Approve and continue when an escalation summary says Request a revision or reject", () => {
    const escalationDecision: LawhDecision = {
      id: "task-plan-esc",
      projectId: "gridcalc",
      workflowId: "wf-esc",
      title: "Plan needs your decision",
      summary: "Plan review stopped with unresolved issues. Request a revision or reject.",
      url: "",
      status: "pending",
      at: 1000,
      severity: "normal",
      source: "task",
      taskKind: "escalation",
      escalated: true,
      taskRevision: 1,
      options: [
        { id: "accept", label: "Approve and continue", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
        { id: "reject", label: "Reject", votes: 0, recommended: false },
      ],
      myVote: null,
      lockedOption: null,
    };

    render(DecisionCard, { props: { decision: escalationDecision } });
    const acceptBtn = screen.getByTestId("decision-option-accept");
    expect(acceptBtn.className).not.toContain("btn-primary");
  });
});

describe("Defect 5: Pending tool approvals surfaced in ReadingRoom, RightPane, LeftNav, and StatusBar", () => {
  it("shows active tool approvals in ReadingRoom, RightPane Decisions tab, LeftNav Reading badge, and StatusBar", () => {
    daemon.state.projects = [makeProject("gridcalc", "gridcalc-sort")];
    daemon.state.activeProjectId = "gridcalc";
    daemon.approvals = [
      {
        turnId: "turn-1",
        requestId: "req-1",
        toolName: "Bash",
        summary: "npm test",
        detail: "npm test",
        expiresAt: Date.now() + 60_000,
        projectId: "gridcalc",
        subThreadId: null,
      },
    ];
    vi.spyOn(daemon, "refreshDecisions").mockResolvedValue([]);
    vi.spyOn(daemon, "refreshTasks").mockResolvedValue([]);

    // 1. ReadingRoom: Pending count > 0, approval card rendered, no "Nothing waiting on you".
    const room = render(ReadingRoom);
    expect(screen.queryByTestId("reading-empty")).toBeNull();
    expect(screen.queryByText("Nothing waiting on you")).toBeNull();
    expect(screen.getByTestId("reading-approvals")).toBeInTheDocument();
    expect(screen.getByTestId("approval-card")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Pending/ })).toHaveTextContent("1");
    room.unmount();

    // 2. RightPane Decisions tab: approval card rendered, no "No decision is waiting.", pending count shown.
    ui.setRightTab("lawh");
    const pane = render(RightPane);
    expect(screen.queryByText("No decision is waiting.")).toBeNull();
    expect(screen.getByTestId("right-pane-approvals")).toBeInTheDocument();
    expect(screen.getByTestId("approval-card")).toBeInTheDocument();
    expect(screen.getByTestId("right-tab-lawh-count")).toHaveTextContent("1");
    pane.unmount();

    // 3. LeftNav: Reading badge includes tool approval count.
    const nav = render(LeftNav);
    const readingBtn = screen.getByTestId("nav-view-inbox");
    expect(readingBtn).toHaveAttribute("aria-label", "Reading (1 pending)");
    expect(readingBtn).toHaveTextContent("1");
    nav.unmount();

    // 4. StatusBar: pending badge is consistent with active approvals.
    const bar = render(StatusBar);
    expect(within(bar.container).getByTestId("escalation-badge")).toHaveTextContent("1");
    bar.unmount();
  });
});

describe("Defect 6: VirtualStream tail-following, ResizeObserver shrink, measure cleanup, and jump-to-latest", () => {
  type Row = { id: string; text: string };
  const row = createRawSnippet<[Row]>((item) => ({
    render: () => `<p class="row">${item().text}</p>`,
  }));
  const makeRows = (n: number): Row[] => Array.from({ length: n }, (_, i) => ({ id: `r${i}`, text: `row ${i}` }));

  it("stays pinned to bottom after async row height growth and container shrink, cleans up on destroy, and shows Jump to latest when scrolled up", async () => {
    const observed = new Map<Element, ResizeObserverCallback>();
    const unobserved: Element[] = [];
    const OriginalRO = globalThis.ResizeObserver;
    class MockResizeObserver {
      private cb: ResizeObserverCallback;
      constructor(cb: ResizeObserverCallback) {
        this.cb = cb;
      }
      observe(el: Element) {
        observed.set(el, this.cb);
      }
      unobserve(el: Element) {
        unobserved.push(el);
        observed.delete(el);
      }
      disconnect() {
        for (const [el, cb] of [...observed.entries()]) {
          if (cb === this.cb) observed.delete(el);
        }
      }
    }
    vi.stubGlobal("ResizeObserver", MockResizeObserver);

    try {
      const { container, rerender } = render(VirtualStream<Row>, {
        props: { items: makeRows(20), row, label: "chat", followTail: true, testId: "stream-d6" },
      });
      flushSync();

      const scroller = container.querySelector('[data-testid="stream-d6"]') as HTMLDivElement;
      expect(scroller).not.toBeNull();

      let mockScrollHeight = 1400;
      let mockClientHeight = 400;
      let mockScrollTop = 1000;
      Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => mockScrollHeight });
      Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => mockClientHeight });
      Object.defineProperty(scroller, "scrollTop", {
        configurable: true,
        get: () => mockScrollTop,
        set: (v: number) => {
          mockScrollTop = v;
        },
      });
      scroller.scrollTo = vi.fn((opts?: ScrollToOptions | number, y?: number) => {
        if (typeof opts === "number") mockScrollTop = y ?? 0;
        else if (opts && typeof opts.top === "number") mockScrollTop = opts.top;
      }) as never;

      // Sync baseline at bottom.
      fireEvent.scroll(scroller);

      // 1. Container shrinks (e.g., DevRunCard/SubThreadDock opens) while pinned at bottom.
      mockClientHeight = 200;
      const scrollerCb = observed.get(scroller);
      expect(scrollerCb).toBeDefined();
      scrollerCb!([], {} as ResizeObserver);
      await waitFor(() => expect(mockScrollTop).toBe(1200));
      expect(screen.queryByTestId("virtual-stream-jump-latest")).toBeNull();

      // 2. Async row height growth while pinned at bottom (scrollHeight grows, browser fires scroll with old scrollTop).
      mockScrollHeight = 1750;
      fireEvent.scroll(scroller);
      await waitFor(() => expect(mockScrollTop).toBe(1550));
      expect(screen.queryByTestId("virtual-stream-jump-latest")).toBeNull();

      // 3. User genuinely scrolls up -> shows "Jump to latest", clicking it jumps back to bottom.
      mockScrollTop = 300;
      fireEvent.scroll(scroller);
      const jumpBtn = await screen.findByTestId("virtual-stream-jump-latest");
      expect(jumpBtn).toBeVisible();
      await userEvent.click(jumpBtn);
      await waitFor(() => expect(mockScrollTop).toBe(1550));
      await waitFor(() => expect(screen.queryByTestId("virtual-stream-jump-latest")).toBeNull());

      // 4. Shrinking list unmounts detached row elements and cleans up ResizeObserver via measureElement(null).
      const beforeUnobserve = unobserved.length;
      await rerender({ items: makeRows(2) });
      flushSync();
      await waitFor(() => expect(unobserved.length).toBeGreaterThan(beforeUnobserve));
    } finally {
      vi.stubGlobal("ResizeObserver", OriginalRO);
    }
  });
});

describe("Defect 7: Cancelled not_done cards, first message text, raw local-<uuid> title, and completed DevRunCard lint status", () => {
  it("keeps cancelled Not done: review tasks withdrawn and locked across refreshTasks and never resurrects Needs you", async () => {
    applyStoredEvents(
      daemon.state,
      [
        storedEv("LAWH.DECISION.PUBLISHED", {
          decisionId: "task-nd-1",
          projectId: "gridcalc",
          workflowId: "wf-1",
          title: "Not done: review",
          summary: "2 review comments still need a response.",
          source: "task",
          taskKind: "acceptance",
          escalated: true,
          revision: 1,
          subject: { kind: "not_done" },
          options: [{ id: "request_revision", label: "Check again", votes: 0, recommended: true }],
        }),
        storedEv("TASK.GATE.CANCELLED", { task_id: "task-nd-1" }),
      ],
      false,
      [],
    );

    vi.spyOn(daemon, "request").mockResolvedValue({
      tasks: [
        {
          task_id: "task-nd-1",
          kind: "acceptance",
          state: "cancelled",
          workflow_id: "wf-1",
          project_id: "gridcalc",
          title: "Not done: review",
          summary: "2 review comments still need a response.",
          revision: 2,
          subject: { kind: "not_done" },
          options: [{ id: "request_revision", label: "Check again" }],
          created_at: "2026-12-05T00:00:00Z",
        },
      ],
    } as never);

    await daemon.refreshTasks();
    const updated = daemon.state.decisions.find((d) => d.id === "task-nd-1")!;
    expect(updated.status).toBe("decided");
    expect(updated.lawhStatus).toBe("withdrawn");

    render(DecisionCard, { props: { decision: updated } });
    expect(screen.queryByTestId("decision-needs-you")).toBeNull();
    expect(screen.queryByTestId("decision-actions")).toBeNull();
    expect(screen.getByText("Locked")).toBeInTheDocument();
  });

  it("displays typed user text on ORC.MESSAGE.SUBMITTED even when requirementsRunId is present", () => {
    const state = initialDaemonState();
    applyStoredEvents(
      state,
      [
        storedEv("ORC.MESSAGE.SUBMITTED", {
          projectId: "gridcalc",
          author: "you",
          requirementsRunId: "req-1",
          text: "Add a stable numeric sort command to gridcalc",
        }),
      ],
      false,
      [],
    );

    const rows = state.threads["gridcalc"] ?? [];
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({
      kind: "message",
      text: "Add a stable numeric sort command to gridcalc",
    });
  });

  it("humanizes Clarify issue local-<uuid> to Clarify requirements and treats local-<uuid> as an opaque id", () => {
    const rawId = "local-9f8e7d6c-1234-4abc-9def-0123456789ab";
    expect(isOpaqueId(rawId)).toBe(true);
    expect(plainDecisionTitle(`Clarify issue ${rawId}`)).toBe("Clarify requirements");
    expect(plainDecisionTitle("Clarify issue ISSUE-42")).toBe("Clarify issue ISSUE-42");
  });

  it("does not display Not yet for lintPassed === null on a completed DevRunCard", () => {
    vi.spyOn(daemon, "request").mockResolvedValue({
      run_id: "cod-done",
      kind: "coding",
      project_id: "gridcalc",
      thread_id: "orc:gridcalc",
      status: "completed",
      stage: "verify",
      waiting_for: "none",
      waiting_for_you: false,
      wait: null,
      summary: { tests_written: 6, tests_failed: 6, tests_passed: true, lint_passed: null },
      hypotheses: [],
      experiments: [],
      questions: [],
      documents: [],
      children: [],
    } as never);

    const run = normalizeRun({
      run_id: "cod-done",
      kind: "coding",
      project_id: "gridcalc",
      thread_id: "orc:gridcalc",
      status: "completed",
      stage: "verify",
      waiting_for: "none",
      waiting_for_you: false,
      wait: null,
      summary: { tests_written: 6, tests_failed: 6, tests_passed: true, lint_passed: null },
    })!;

    render(DevRunCard, { props: { run } });
    expect(screen.getByTestId("devrun-status")).toHaveTextContent("Change written test-first and checked");
    const codingSummary = screen.getByTestId("devrun-coding-summary");
    expect(codingSummary.textContent).not.toContain("Not yet");
    expect(codingSummary.textContent).toContain("Not configured");
  });
});

describe("Codex review regressions (PR #414 blockers & minors)", () => {
  it("RunCompletionCard requires both workflowId and projectId to match and opens always_escalate not_done cards", async () => {
    daemon.state.projects = [makeProject("gridcalc", "gridcalc-sort")];
    daemon.state.activeProjectId = "gridcalc";
    daemon.state.decisions = [
      {
        id: "task-other-wf",
        projectId: "gridcalc",
        workflowId: "wf-other",
        title: "Not done: review",
        summary: "Other workflow",
        url: "",
        status: "pending",
        at: 1000,
        severity: "normal",
        source: "task",
        taskKind: "acceptance",
        taskRevision: 1,
        notDone: true,
        options: [{ id: "request_revision", label: "Check again", votes: 0, recommended: true }],
        myVote: null,
        lockedOption: null,
      },
    ];

    const completion: RunCompletionItem = {
      kind: "completion",
      id: "comp-wf-current",
      workflowId: "wf-current",
      projectId: "gridcalc",
      at: 2000,
      verdict: "not_finished",
      checks: [{ id: "review", ok: false, reason: "2 review comments still need a response." }],
      askedItems: [],
      summary: "2 review comments still need a response.",
      nextStep: { label: "Address 2 review comments", action: "address_review" },
    };

    const answerSpy = vi.spyOn(daemon, "answerDecision").mockResolvedValue({ state: "committed", settled: true });
    const sendOrcSpy = vi.spyOn(daemon, "sendOrc").mockResolvedValue(null);

    const view1 = render(RunCompletionCard, { props: { completion } });
    await userEvent.click(screen.getByRole("button", { name: "Address 2 review comments" }));
    expect(answerSpy).not.toHaveBeenCalled();
    expect(sendOrcSpy).toHaveBeenCalledWith("Address 2 review comments", expect.any(String));
    view1.unmount();

    // Matching always_escalate not_done task opens/focuses the card instead of bypassing explicit acknowledgement.
    sendOrcSpy.mockClear();
    daemon.state.decisions.push({
      id: "task-current-esc",
      projectId: "gridcalc",
      workflowId: "wf-current",
      title: "Not done: review",
      summary: "Needs explicit ack",
      url: "",
      status: "pending",
      at: 2000,
      severity: "always_escalate",
      source: "task",
      taskKind: "escalation",
      taskRevision: 1,
      notDone: true,
      options: [{ id: "request_revision", label: "Check again", votes: 0, recommended: true }],
      myVote: null,
      lockedOption: null,
    });
    render(RunCompletionCard, { props: { completion } });
    await userEvent.click(screen.getByRole("button", { name: "Address 2 review comments" }));
    expect(answerSpy).not.toHaveBeenCalled();
    expect(sendOrcSpy).not.toHaveBeenCalled();
    expect(ui.focusDecision).toBe("task-current-esc");
    expect(ui.rightTab).toBe("lawh");
  });

  it("VirtualStream with resetScrollKey set stays unpinned and shows Jump to latest when user scrolls up", async () => {
    type Row = { id: string; text: string };
    const row = createRawSnippet<[Row]>((item) => ({
      render: () => `<p class="row">${item().text}</p>`,
    }));
    const makeRows = (n: number): Row[] => Array.from({ length: n }, (_, i) => ({ id: `r${i}`, text: `row ${i}` }));

    const { container, rerender } = render(VirtualStream<Row>, {
      props: { items: makeRows(20), row, label: "chat", followTail: true, resetScrollKey: 1, testId: "stream-reset-key" },
    });
    flushSync();

    const scroller = container.querySelector('[data-testid="stream-reset-key"]') as HTMLDivElement;
    let mockScrollTop = 1000;
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => 1400 });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 400 });
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => mockScrollTop,
      set: (v: number) => {
        mockScrollTop = v;
      },
    });
    scroller.scrollTo = vi.fn((opts?: ScrollToOptions | number, y?: number) => {
      if (typeof opts === "number") mockScrollTop = y ?? 0;
      else if (opts && typeof opts.top === "number") mockScrollTop = opts.top;
    }) as never;

    fireEvent.scroll(scroller);
    mockScrollTop = 250;
    fireEvent.scroll(scroller);

    // Must remain scrolled up and show Jump to latest without resetScrollKey re-pinning it!
    const jumpBtn = await screen.findByTestId("virtual-stream-jump-latest");
    expect(jumpBtn).toBeVisible();
    expect(mockScrollTop).toBe(250);

    // Incrementing resetScrollKey explicitly re-pins to the bottom.
    await rerender({ resetScrollKey: 2 });
    await waitFor(() => expect(mockScrollTop).toBe(1000));
    await waitFor(() => expect(screen.queryByTestId("virtual-stream-jump-latest")).toBeNull());
  });

  it("DecisionCard exposes fallback controls when clarification refreshTasks returns empty or fails", async () => {
    const decision: LawhDecision = {
      id: "task-clarify-fail",
      projectId: "gridcalc",
      workflowId: "wf-clarify-fail",
      title: "Clarify requirements",
      summary: "Open questions.",
      url: "",
      status: "pending",
      at: 1000,
      severity: "normal",
      source: "task",
      taskKind: "clarification",
      taskRevision: 1,
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
        { id: "reject", label: "Reject", votes: 0, recommended: false },
      ],
      myVote: null,
      lockedOption: null,
    };

    // Empty fetch resolves with 0 questions -> exits loading and reveals fallback actions (no Accept without answers).
    vi.spyOn(daemon, "refreshTasks").mockResolvedValueOnce([]);
    const view1 = render(DecisionCard, { props: { decision } });
    await waitFor(() => expect(screen.queryByTestId("clarification-loading")).toBeNull());
    expect(screen.getByTestId("decision-option-reject")).toBeEnabled();
    expect(screen.getByTestId("decision-option-request_revision")).toBeEnabled();
    expect(screen.queryByTestId("decision-option-accept")).toBeNull();
    view1.unmount();

    // Failed fetch rejects -> exits loading and reveals fallback actions.
    vi.spyOn(daemon, "refreshTasks").mockRejectedValueOnce(new Error("daemon offline"));
    render(DecisionCard, { props: { decision: { ...decision, id: "task-clarify-err" } } });
    await waitFor(() => expect(screen.queryByTestId("clarification-loading")).toBeNull());
    expect(screen.getByTestId("decision-option-reject")).toBeEnabled();
    expect(screen.getByTestId("decision-option-request_revision")).toBeEnabled();
  });

  it("preserves local echo text when real ORC.MESSAGE.SUBMITTED arrives with requirementsRunId and omitted text", () => {
    const state = initialDaemonState();
    pushThread(state, "gridcalc", {
      kind: "message",
      id: "cmd-local-echo",
      at: 1000,
      role: "user",
      author: "you",
      streaming: false,
      text: "Sort numbers ascending with stable ties",
    });

    applyStoredEvents(
      state,
      [
        storedEv("ORC.MESSAGE.SUBMITTED", {
          projectId: "gridcalc",
          author: "user",
          messageId: "msg-99",
          commandId: "cmd-local-echo",
          requirementsRunId: "req-42",
        }),
      ],
      false,
      [],
    );

    const rows = state.threads["gridcalc"] ?? [];
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({
      kind: "message",
      id: "cmd-local-echo",
      text: "Sort numbers ascending with stable ties",
    });
  });

  it("RightPane Decisions tab badge counts pending decisions across projects to match displayed cards", () => {
    daemon.state.projects = [makeProject("gridcalc", "gridcalc-sort"), makeProject("other", "other-proj")];
    daemon.state.activeProjectId = "gridcalc";
    daemon.state.decisions = [
      {
        id: "task-other-proj",
        projectId: "other",
        title: "Accept other plan",
        summary: "",
        url: "",
        status: "pending",
        at: 1000,
        severity: "normal",
        source: "task",
        taskKind: "acceptance",
        taskRevision: 1,
        options: [{ id: "accept", label: "Accept", votes: 0, recommended: true }],
        myVote: null,
        lockedOption: null,
      },
    ];
    vi.spyOn(daemon, "refreshDecisions").mockResolvedValue([]);
    vi.spyOn(daemon, "refreshTasks").mockResolvedValue([]);

    ui.setRightTab("lawh");
    render(RightPane);
    expect(screen.getByTestId("decision-task-other-proj")).toBeVisible();
    expect(screen.getByTestId("right-tab-lawh-count")).toHaveTextContent("1");
  });

  it("demotes Approve and continue on plan escalations via structural metadata even without English summary", () => {
    const escalationDecision: LawhDecision = {
      id: "task-plan-esc-structural",
      projectId: "gridcalc",
      workflowId: "wf-esc-ar",
      title: "Plan needs your decision",
      summary: "توقفت مراجعة الخطة بانتظار قرارك.",
      url: "",
      status: "pending",
      at: 1000,
      severity: "normal",
      source: "task",
      taskKind: "escalation",
      escalated: true,
      taskRevision: 1,
      escalation: {
        reasonCode: "RoundsExhausted",
        reason: null,
        question: null,
        issues: ["Missing edge-case tests"],
        reviews: null,
        reviewKind: "plan",
        reviewId: null,
      },
      options: [
        { id: "accept", label: "Approve and continue", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
        { id: "reject", label: "Reject", votes: 0, recommended: false },
      ],
      myVote: null,
      lockedOption: null,
    };

    render(DecisionCard, { props: { decision: escalationDecision } });
    expect(screen.getByTestId("decision-option-accept").className).not.toContain("btn-primary");
  });
});

describe("PR #413 & PR #415 UI audit bug fixes", () => {
  it("PR #413 #1: delivers free-text reply to sole remaining clarification question as accept + answers", async () => {
    const responses: Record<string, unknown>[] = [];
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: Record<string, unknown> };
      if (op["op"] === "task_respond") {
        responses.push(op);
        return { task: { task_id: "task-clar-sole", state: "resolved", revision: 8, response: { decision: op["response"] } } };
      }
      return {};
    });

    const decision: LawhDecision = {
      id: "task-clar-sole",
      projectId: "gridcalc",
      workflowId: "wf-1",
      title: "Clarify requirements",
      summary: "1 open point.",
      url: "",
      status: "pending",
      at: 1000,
      severity: "always_escalate",
      source: "task",
      taskKind: "clarification",
      subjectKind: "requirements",
      taskRevision: 7,
      questions: [{ id: "op-2", text: "Which units?", impact: "high" }],
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
        { id: "reject", label: "Reject", votes: 0, recommended: false },
      ],
      myVote: null,
      lockedOption: null,
    };
    daemon.state.decisions = [decision];

    render(DecisionCard, { props: { decision } });
    await fireEvent.click(screen.getByRole("checkbox"));
    await fireEvent.click(screen.getByRole("button", { name: "Reply in your own words" }));
    await fireEvent.input(screen.getByTestId("decision-feedback"), { target: { value: "Metres, including altitude." } });
    await fireEvent.click(screen.getByTestId("decision-confirm-submit"));

    expect(responses).toEqual([
      {
        op: "task_respond",
        task_id: "task-clar-sole",
        expected_revision: 7,
        response: "accept",
        answers: [{ questionId: "op-2", answer: "Metres, including altitude." }],
      },
    ]);
  });

  it("PR #413 #2: gives recommended Check again btn-primary on a not_done card", () => {
    const decision: LawhDecision = {
      id: "task-not-done-primary",
      projectId: "gridcalc",
      workflowId: "wf-1",
      title: "Not done: review",
      summary: "Choose Check again after addressing failed checks.",
      url: "",
      status: "pending",
      at: 1000,
      severity: "always_escalate",
      source: "task",
      taskKind: "escalation",
      taskRevision: 1,
      notDone: true,
      options: [
        { id: "request_revision", label: "Check again", votes: 0, recommended: true },
        { id: "reject", label: "Stop run", votes: 0, recommended: false },
      ],
      myVote: null,
      lockedOption: null,
    };

    render(DecisionCard, { props: { decision } });
    expect(screen.getByRole("button", { name: "Check again" })).toHaveClass("btn-primary");
  });

  it("PR #413 #3 & #4: cold inbox normalization preserves Allow/Deny for peer_message and Approve and continue for ordinary escalations", async () => {
    vi.spyOn(daemon, "request").mockResolvedValue({
      tasks: [
        {
          task_id: "task-peer-cold",
          kind: "peer_message",
          state: "pending",
          project_id: "gridcalc",
          workflow_id: "wf-peer",
          title: "Allow message from other project?",
          summary: "",
          revision: 3,
          subject: { kind: "peer_message" },
        },
        {
          task_id: "task-esc-cold",
          kind: "escalation",
          state: "pending",
          project_id: "gridcalc",
          workflow_id: "wf-esc",
          title: "Plan needs decision",
          summary: "",
          revision: 4,
          subject: { stage_id: "plan" },
        },
      ],
    } as never);

    const decisions = await daemon.refreshTasks();
    const peer = decisions.find((d) => d.id === "task-peer-cold")!;
    const esc = decisions.find((d) => d.id === "task-esc-cold")!;

    const peerView = render(DecisionCard, { props: { decision: peer } });
    expect(within(screen.getByTestId("decision-actions")).getAllByRole("button").map((b) => b.textContent?.trim())).toEqual([
      "Allow",
      "Deny",
    ]);
    peerView.unmount();

    render(DecisionCard, { props: { decision: esc } });
    expect(screen.getByRole("button", { name: "Approve and continue" })).toBeInTheDocument();
  });

  it("PR #413 #6: accepts cleanly without leaking an abandoned revision draft into feedback", async () => {
    const responses: Record<string, unknown>[] = [];
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: Record<string, unknown> };
      if (op["op"] === "task_respond") {
        responses.push(op);
        return { task: { task_id: "task-clean-accept", state: "resolved", revision: 8, response: { decision: op["response"] } } };
      }
      return {};
    });

    const decision: LawhDecision = {
      id: "task-clean-accept",
      projectId: "gridcalc",
      workflowId: "wf-1",
      title: "Accept the plan",
      summary: "",
      url: "",
      status: "pending",
      at: 1000,
      severity: "normal",
      source: "task",
      taskKind: "acceptance",
      taskRevision: 7,
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
      ],
      myVote: null,
      lockedOption: null,
    };
    daemon.state.decisions = [decision];

    render(DecisionCard, { props: { decision } });
    await fireEvent.click(screen.getByTestId("decision-option-request_revision"));
    await fireEvent.input(screen.getByTestId("decision-feedback"), { target: { value: "Abandoned edit" } });
    await fireEvent.click(screen.getByRole("button", { name: "Accept" }));

    expect(responses).toEqual([
      { op: "task_respond", task_id: "task-clean-accept", expected_revision: 7, response: "accept" },
    ]);
  });

  it("PR #413 #7: ApprovalCard does not show Copied when clipboard API is absent", async () => {
    vi.stubGlobal("navigator", Object.create(navigator, { clipboard: { value: undefined } }));
    try {
      render(ApprovalCard, {
        props: {
          approval: { turnId: "t1", requestId: "r1", toolName: "Bash", summary: "pnpm test", detail: "pnpm test", expiresAt: null },
          now: 0,
        },
      });
      const button = screen.getByTestId("approval-copy");
      const labelBefore = button.textContent;
      await fireEvent.click(button);
      expect(button.textContent).toBe(labelBefore);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("PR #413 #8: PrPanel keeps a new review comment drafted while a previous submission is in flight", async () => {
    let finishPost!: () => void;
    const pendingPost = new Promise<void>((resolve) => {
      finishPost = resolve;
    });
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: { op: string } };
      if (op.op === "pr_read") return { pr: { number: 8, title: "Sort", head_sha: "1234567" } };
      if (op.op === "pr_review") return pendingPost;
      return {};
    });

    render(PrPanel, { props: { repo: "sample/gridcalc", number: 8, stackId: "gridcalc" } });
    await screen.findByRole("button", { name: "Add comment on 1234567" });

    async function addComment(text: string): Promise<void> {
      await fireEvent.input(screen.getByLabelText("Comment file path"), { target: { value: "src/sort.ts" } });
      await fireEvent.input(screen.getByLabelText("Comment line"), { target: { value: "12" } });
      await fireEvent.input(screen.getByLabelText("Comment body"), { target: { value: text } });
      await fireEvent.click(screen.getByRole("button", { name: /Add comment on/ }));
    }

    await addComment("Already submitted");
    await fireEvent.click(screen.getByRole("checkbox"));
    await fireEvent.click(screen.getByRole("button", { name: "Post review" }));
    await addComment("Save for the next review");

    finishPost();
    await tick();
    await waitFor(() => expect(screen.getByRole("status")).toBeVisible());
    expect(screen.getByTestId("review-comments")).toHaveTextContent("Save for the next review");
    expect(screen.getByTestId("review-comments")).not.toHaveTextContent("Already submitted");
  });

  it("PR #415 #4: recordAgentWaitFinished updates only the named wait when two waits share a target", () => {
    const state = initialDaemonState();
    const pair = { fromThreadId: "owner", targetThreadId: "reviewer" };
    applyBatch(state, [
      { kind: "thread.agent_wait.started", ...pair, id: "first", at: 1 },
      { kind: "thread.agent_wait.started", ...pair, id: "next", at: 2 },
      { kind: "thread.agent_wait.finished", ...pair, id: "first", timedOut: false, at: 3 },
    ]);
    expect(state.threads["owner"]).toMatchObject([
      { id: "first", status: "finished" },
      { id: "next", status: "waiting" },
    ]);
  });

  it("recovers out of clarification loading when native tammad.connection disconnects mid-fetch and retries on reconnect", async () => {
    applyBatch(daemon.state, [{ kind: "tammad.connection", state: "connected" }]);
    let resolveFirst!: (v: LawhDecision[]) => void;
    const firstFetch = new Promise<LawhDecision[]>((resolve) => {
      resolveFirst = resolve;
    });
    const refreshSpy = vi
      .spyOn(daemon, "refreshTasks")
      .mockReturnValueOnce(firstFetch)
      .mockResolvedValueOnce([]);

    const decision: LawhDecision = {
      id: "task-clarify-disc",
      projectId: "gridcalc",
      workflowId: "wf-disc",
      title: "Clarify requirements",
      summary: "Open questions.",
      url: "",
      status: "pending",
      at: 1000,
      severity: "normal",
      source: "task",
      taskKind: "clarification",
      taskRevision: 1,
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
        { id: "reject", label: "Reject", votes: 0, recommended: false },
      ],
      myVote: null,
      lockedOption: null,
    };

    render(DecisionCard, { props: { decision } });
    expect(screen.getByTestId("clarification-loading")).toBeInTheDocument();
    expect(refreshSpy).toHaveBeenCalledTimes(1);

    // Native disconnect updates state.live while connection.phase stays "connected":
    // spinner clears and fallback actions appear immediately.
    applyBatch(daemon.state, [{ kind: "tammad.connection", state: "disconnected", reason: "socket closed" }]);
    expect(daemon.connection.phase).toBe("connected");
    await waitFor(() => expect(screen.queryByTestId("clarification-loading")).toBeNull());
    expect(screen.getByTestId("decision-option-reject")).toBeEnabled();
    expect(screen.getByTestId("decision-option-request_revision")).toBeEnabled();

    // Settling the stale discarded promise does not break state; native reconnect retries once cleanly.
    resolveFirst([]);
    applyBatch(daemon.state, [{ kind: "tammad.connection", state: "connected" }]);
    await waitFor(() => expect(refreshSpy).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(screen.queryByTestId("clarification-loading")).toBeNull());
  });

  it("retries clarification fetch on native reconnect after an earlier fetch rejected", async () => {
    applyBatch(daemon.state, [{ kind: "tammad.connection", state: "connected" }]);
    const refreshSpy = vi
      .spyOn(daemon, "refreshTasks")
      .mockRejectedValueOnce(new Error("daemon disconnected"))
      .mockResolvedValueOnce([]);

    const decision: LawhDecision = {
      id: "task-clarify-reject-reconn",
      projectId: "gridcalc",
      workflowId: "wf-reject-reconn",
      title: "Clarify requirements",
      summary: "Open questions.",
      url: "",
      status: "pending",
      at: 1000,
      severity: "normal",
      source: "task",
      taskKind: "clarification",
      taskRevision: 1,
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
        { id: "reject", label: "Reject", votes: 0, recommended: false },
      ],
      myVote: null,
      lockedOption: null,
    };

    render(DecisionCard, { props: { decision } });
    await waitFor(() => expect(screen.queryByTestId("clarification-loading")).toBeNull());
    expect(refreshSpy).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId("decision-option-reject")).toBeEnabled();

    // Native disconnect clears the failed fetch guard; reconnect triggers a fresh retry.
    applyBatch(daemon.state, [{ kind: "tammad.connection", state: "disconnected" }]);
    flushSync();
    applyBatch(daemon.state, [{ kind: "tammad.connection", state: "connected" }]);
    await waitFor(() => expect(refreshSpy).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(screen.queryByTestId("clarification-loading")).toBeNull());
  });

  it("issues a fresh real task_inbox request when batched disconnect and reconnect arrive while the first read is pending and later rejects", async () => {
    applyBatch(daemon.state, [{ kind: "tammad.connection", state: "connected" }]);
    let rejectFirst!: (err: Error) => void;
    let resolveSecond!: (raw: unknown) => void;
    let inboxCalls = 0;

    vi.spyOn(daemon, "request").mockImplementation((_cmd, args) => {
      const { op } = args as { op: Record<string, unknown> };
      if (op["op"] === "task_inbox") {
        inboxCalls += 1;
        if (inboxCalls === 1) {
          return new Promise((_resolve, reject) => {
            rejectFirst = reject;
          });
        }
        return new Promise((resolve) => {
          resolveSecond = resolve;
        });
      }
      return Promise.resolve({});
    });

    const decision: LawhDecision = {
      id: "task-clarify-coalesced",
      projectId: "gridcalc",
      workflowId: "wf-coalesced",
      title: "Clarify requirements",
      summary: "Open questions.",
      url: "",
      status: "pending",
      at: 1000,
      severity: "normal",
      source: "task",
      taskKind: "clarification",
      taskRevision: 1,
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
        { id: "reject", label: "Reject", votes: 0, recommended: false },
      ],
      myVote: null,
      lockedOption: null,
    };
    daemon.state.decisions = [decision];

    render(DecisionCard, { props: { decision } });
    expect(screen.getByTestId("clarification-loading")).toBeInTheDocument();
    expect(inboxCalls).toBe(1);

    // Batched disconnect + reconnect while the first task_inbox RPC is still pending:
    // the real refreshTasks store must start a fresh task_inbox request instead of joining the dying read.
    applyBatch(daemon.state, [
      { kind: "tammad.connection", state: "disconnected", reason: "socket reset" },
      { kind: "tammad.connection", state: "connected" },
    ]);
    await waitFor(() => expect(inboxCalls).toBe(2));

    // The stale pre-reconnect request rejects after reconnect: must not poison the fresh read.
    rejectFirst(new Error("old socket closed"));
    await tick();
    expect(screen.getByTestId("clarification-loading")).toBeInTheDocument();

    // Fresh request resolves with the hydrated questions and clears the spinner.
    resolveSecond({
      tasks: [
        {
          task_id: "task-clarify-coalesced",
          project_id: "gridcalc",
          workflow_id: "wf-coalesced",
          kind: "clarification",
          title: "Clarify requirements",
          summary: "1 open question.",
          state: "pending",
          revision: 1,
          subject: {
            kind: "requirements",
            questions: [{ questionId: "q-sort", question: "Should ties preserve row order?", impact: "high" }],
          },
          options: [
            { id: "accept", label: "Accept", recommended: true },
            { id: "request_revision", label: "Request revision", recommended: false },
            { id: "reject", label: "Reject", recommended: false },
          ],
        },
      ],
    });
    await waitFor(() => expect(screen.queryByTestId("clarification-loading")).toBeNull());
    expect(daemon.state.decisions.find((d) => d.id === "task-clarify-coalesced")?.questions).toEqual([
      { id: "q-sort", text: "Should ties preserve row order?", impact: "high" },
    ]);
  });

  it("keeps ordinary single-question clarity-check free-text replies on request_revision while requirements open points send accept + answers", async () => {
    const responses: Record<string, unknown>[] = [];
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: Record<string, unknown> };
      if (op["op"] === "task_respond") {
        responses.push(op);
        return { task: { task_id: op["task_id"], state: "resolved", revision: 8, response: { decision: op["response"] } } };
      }
      return {};
    });

    const docClarification: LawhDecision = {
      id: "task-clar-doc",
      projectId: "gridcalc",
      workflowId: "wf-doc",
      title: "Clarify requirements",
      summary: "1 open question.",
      url: "",
      status: "pending",
      at: 1000,
      severity: "normal",
      source: "task",
      taskKind: "clarification",
      subjectKind: "document",
      taskRevision: 7,
      questions: [{ id: "q-1", text: "Which sort order?", impact: "high" }],
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
        { id: "reject", label: "Reject", votes: 0, recommended: false },
      ],
      myVote: null,
      lockedOption: null,
    };
    daemon.state.decisions = [docClarification];

    render(DecisionCard, { props: { decision: docClarification } });
    await fireEvent.click(screen.getByRole("button", { name: "Reply in your own words" }));
    await fireEvent.input(screen.getByTestId("decision-feedback"), { target: { value: "Rerun with ascending order." } });
    await fireEvent.click(screen.getByTestId("decision-confirm-submit"));

    expect(responses).toEqual([
      {
        op: "task_respond",
        task_id: "task-clar-doc",
        expected_revision: 7,
        response: "request_revision",
        feedback: "Rerun with ascending order.",
      },
    ]);
  });

  it("PrPanel preserves review summary text typed while a previous pr_review submission is in flight", async () => {
    let finishPost!: () => void;
    const pendingPost = new Promise<void>((resolve) => {
      finishPost = resolve;
    });
    const sentBodies: string[] = [];
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: { op: string; body?: string } };
      if (op.op === "pr_read") return { pr: { number: 8, title: "Sort", head_sha: "1234567" } };
      if (op.op === "pr_review") {
        sentBodies.push(op.body ?? "");
        return pendingPost;
      }
      return {};
    });

    render(PrPanel, { props: { repo: "sample/gridcalc", number: 8, stackId: "gridcalc" } });
    await screen.findByRole("button", { name: "Add comment on 1234567" });

    await fireEvent.input(screen.getByLabelText("Comment file path"), { target: { value: "src/sort.ts" } });
    await fireEvent.input(screen.getByLabelText("Comment line"), { target: { value: "12" } });
    await fireEvent.input(screen.getByLabelText("Comment body"), { target: { value: "Initial note" } });
    await fireEvent.click(screen.getByRole("button", { name: /Add comment on/ }));

    const summaryInput = screen.getByLabelText("Review summary") as HTMLInputElement;
    await fireEvent.input(summaryInput, { target: { value: "First review summary" } });
    await fireEvent.click(screen.getByRole("checkbox"));
    await fireEvent.click(screen.getByRole("button", { name: "Post review" }));

    // Edit summary while the first request is still in flight.
    await fireEvent.input(summaryInput, { target: { value: "Draft summary for next review" } });

    finishPost();
    await tick();
    await waitFor(() => expect(screen.getByRole("status")).toBeVisible());
    expect(sentBodies).toEqual(["First review summary"]);
    expect(summaryInput.value).toBe("Draft summary for next review");
  });
});
