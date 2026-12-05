/**
 * Regression suite for v0.1.40 gridcalc-sort desktop UI & store defects (Defects 1, 3, 4, 5, 6, 7).
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { createRawSnippet, flushSync } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { devruns, normalizeRun } from "../../devruns/devruns.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import type { LawhDecision, Project, RunCompletionItem, StoredEvent } from "../../ipc/types";
import { isOpaqueId } from "../../lawh/document-view";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents, plainDecisionSummary, plainDecisionTitle } from "../../stores/projection";
import { initialDaemonState, type Effect } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import DevRunCard from "../canvas/DevRunCard.svelte";
import RunCompletionCard from "../canvas/RunCompletionCard.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";
import LeftNav from "../nav/LeftNav.svelte";
import VirtualStream from "../primitives/VirtualStream.svelte";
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
