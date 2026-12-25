import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { lawhAccess } from "../../lawh/access.svelte";
import { buildOverviewModel, classifyDocType, overviewStatusFingerprint, rollupStatuses } from "../../overview/model";
import { STATUS_BACKOFF_MS, STATUS_RECHECK_DELAY_MS, STATUS_STALE_AFTER_MS, statusAnswers } from "../../overview/status-answer.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { applyWorkflowRoute } from "../../shell/actions";
import { daemon } from "../../stores/daemon.svelte";
import type { StoredEvent, SubThread } from "../../ipc/types";
import { applyStoredEvents, subThreadWaitsOnApproval } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import { isRightTabEnabled, LAYOUT_STORAGE_KEY, resolveRightTab, ui } from "../../stores/ui.svelte";
import ProjectRow from "../nav/ProjectRow.svelte";
import PreferencesView from "../prefs/PreferencesView.svelte";
import RightPane from "./RightPane.svelte";
import {
  RUN_STARTED_1175,
  RUN_WAITING_CODING_8154,
  RUN_WAITING_PERSON_6636,
  STAGE_STARTED_IMPLEMENT_8116,
  SUBTHREAD_CODING_8155,
  SUBTHREAD_WAITING_6637,
  STATUS_CHECK_349_376,
} from "./overview-bench-events.fixture";

function setLawh(on: boolean): void {
  lawhAccess.signedIn = on;
  lawhAccess.enabled = on;
}

function resetState(): void {
  localStorage.clear();
  i18n.setLocale("en");
  i18n.experimental = [];
  setLawh(false);
  ui.load();
  daemon.state = initialDaemonState();
  daemon.approvals = [];
  daemon.secretRequests = [];
  daemon.failedSecretRequests = [];
  statusAnswers.reset();
  daemon.connection.phase = "connected";
}

/** `workflow.status_answer` as tammad answers it; every other daemon call answers nothing. */
function answerStatus(answer: Record<string, unknown> | (() => Promise<unknown>)) {
  return vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
    if (op.op !== "workflow_status_answer") return undefined as never;
    return (typeof answer === "function" ? await answer() : answer) as never;
  });
}

function claim(bucket: string, statement: string, sourceId: string, link: string, waitingOn: string | null = null) {
  return { bucket, entity_key: sourceId, statement, waiting_on: waitingOn, source_id: sourceId, source_link: link, state: "" };
}

function statusAnswer(projectId: string, claims: unknown[], extra: Record<string, unknown> = {}) {
  return {
    project_id: projectId,
    workflow_id: "wf-status-1",
    status: "completed",
    answered_at: "2026-12-19T10:00:00.000Z",
    claims,
    stale_items: [],
    sources_checked: ["event store", "decision board", "workflow runs"],
    sources_unread: [],
    notes: [],
    computed_check_ok: true,
    link: "tamma://workflow/wf-status-1",
    ...extra,
  };
}

beforeEach(() => {
  resetState();
});

afterEach(() => {
  cleanup();
  resetState();
  vi.restoreAllMocks();
});

describe("Right-Pane Overview & Diff/PR toggle (D15-26)", () => {
  it("defaults to Overview tab, hides Diff/PR until enabled in Settings, and persists toggle", async () => {
    expect(ui.rightTab).toBe("overview");
    expect(ui.showDiffPrTab).toBe(false);
    expect(isRightTabEnabled("overview", [])).toBe(true);
    expect(isRightTabEnabled("diff", [])).toBe(false);
    expect(resolveRightTab("diff", [])).toBe("overview");

    render(RightPane);
    expect(screen.getByRole("tab", { name: "Overview" })).toHaveAttribute("aria-selected", "true");
    expect(screen.queryByRole("tab", { name: "Diff / PR" })).toBeNull();
    expect(screen.getByTestId("overview-tab")).toBeTruthy();

    // Non-blank empty states explain what is missing and why when no work has started.
    expect(screen.getByTestId("overview-status-empty")).toHaveTextContent("No live work recorded yet");
    expect(screen.getByTestId("overview-users-empty")).toHaveTextContent("No active assignments");
    expect(screen.getByTestId("overview-tree-empty")).toHaveTextContent("No epics or stories yet");
    expect(screen.getByTestId("subway-queue-empty")).toHaveTextContent("Queue is empty");
    expect(screen.getByTestId("overview-docs-empty")).toHaveTextContent("No active spec, design, or plan yet");
    expect(screen.getByTestId("overview-local-banner")).toBeTruthy();

    cleanup();

    // Enable "Show Diff / PR tab" in Settings -> Window & panels.
    render(PreferencesView, { props: { page: "window" } });
    const toggle = screen.getByTestId("toggle-show-diff-pr-tab");
    expect(toggle).toHaveAttribute("aria-checked", "false");
    await fireEvent.click(toggle);
    expect(ui.showDiffPrTab).toBe(true);

    const saved = JSON.parse(localStorage.getItem(LAYOUT_STORAGE_KEY) ?? "{}") as { showDiffPrTab?: boolean };
    expect(saved.showDiffPrTab).toBe(true);

    cleanup();

    render(RightPane);
    const diffTab = screen.getByRole("tab", { name: "Diff / PR" });
    expect(diffTab).toBeTruthy();
    await fireEvent.click(diffTab);
    expect(ui.rightTab).toBe("diff");
  });

  it("keeps Decisions as its own tab and auto-opens it when signed in with a pending card", () => {
    setLawh(true);
    ui.rightOpen = false;
    ui.autoOpen = true;
    ui.attention("lawh");
    expect(ui.rightOpen).toBe(true);
    expect(ui.rightTab).toBe("lawh");
  });

  it("renders live status, stale flags, per-user tasks, status tree with rollup, subway queue with parallel branches, and inline docs", async () => {
    setLawh(true);
    daemon.state.projects = [
      {
        id: "proj-1",
        name: "TammaDesktop",
        scratch: false,
        branch: "feat/overview",
        pr: { number: 857, state: "open", checks: "passing", url: "https://github.com/Tam-ma/tamma-desktop/pull/857" },
        status: "running",
        currentTask: "Build right-pane overview",
        activeSubThreads: 2,
        pendingDecisions: 1,
        completed: false,
      },
    ];
    daemon.state.activeProjectId = "proj-1";
    daemon.state.milestones = [
      { id: "ms-d15", name: "Epic D15: Flow Catalog", projectId: "proj-1", targetDate: "2026-12-30", progress: 0.5 },
    ];
    daemon.state.tasks = [
      {
        id: "D15-1",
        title: "15 canonical roles",
        status: "done",
        priority: "high",
        milestoneId: "ms-d15",
        projectId: "proj-1",
        source: "linear",
        url: "https://linear.app/tamma/issue/D15-1",
        assignee: "Developer",
        labels: [],
      },
      {
        id: "D15-26",
        title: "Right-pane overview & status-answer",
        status: "in_progress",
        priority: "urgent",
        milestoneId: "ms-d15",
        projectId: "proj-1",
        source: "linear",
        url: "https://linear.app/tamma/issue/D15-26",
        assignee: "Developer",
        labels: [],
      },
      {
        id: "D15-27",
        title: "Wave 7 real-run review",
        status: "todo",
        priority: "medium",
        milestoneId: "ms-d15",
        projectId: "proj-1",
        source: "linear",
        url: "",
        assignee: null,
        labels: [],
      },
    ];
    daemon.state.workflowRuns = {
      "wf-d15": {
        workflowId: "wf-d15",
        projectId: "proj-1",
        definitionId: "adl.feature",
        issueId: "D15-26",
        source: "local",
        status: "running",
        currentStageId: "implement",
        stages: {
          plan: { stageId: "plan", title: "Plan", status: "done", documentId: "doc-plan-1" },
          implement: { stageId: "implement", title: "Implement", status: "running" },
          review: { stageId: "review", title: "Review", status: "waiting", failure: { code: "WAIT", message: "Waiting for reviewer sign-off", details: null } },
        },
        updatedAt: Date.now(),
      },
    };
    daemon.state.subThreads = [
      {
        id: "sub-dev",
        workflowId: "wf-d15",
        projectId: "proj-1",
        agent: "developer",
        title: "Tree & subway map",
        status: "running",
        lines: [],
      },
      {
        id: "sub-test",
        workflowId: "wf-d15",
        projectId: "proj-1",
        agent: "tester",
        title: "RTL & contrast checks",
        status: "waiting",
        lines: [],
      },
    ];
    daemon.state.decisions = [
      {
        id: "dec-1",
        projectId: "proj-1",
        title: "Approve Flow Catalog Spec",
        summary: "15 canonical roles and status-answer flow.",
        url: "https://lawh.tamma.dev/tamma/flow-catalog",
        status: "decided",
        at: Date.now() - 1000,
        severity: "normal",
        options: [{ id: "yes", label: "Approve", votes: 1 }],
        myVote: "yes",
        lockedOption: "yes",
        documentId: "doc-spec-1",
        documentType: "spec",
        documentBody: { summary: "Flow catalog specification accepted." },
        lawhStatus: "stale",
        source: "lawh",
        key: "flow-catalog",
      },
      {
        id: "dec-2",
        projectId: "proj-1",
        title: "Confirm deployment window",
        summary: "Pick rollout window.",
        url: "https://lawh.tamma.dev/tamma/rollout",
        status: "pending",
        at: Date.now(),
        severity: "normal",
        options: [{ id: "now", label: "Now", votes: 0 }],
        myVote: null,
        lockedOption: null,
        source: "lawh",
      },
    ];

    const call = answerStatus(
      statusAnswer(
        "proj-1",
        [
          claim("waiting", "Confirm deployment window — pending", "task:t-2", "tamma://workflow/wf-d15", "You"),
          claim("done", "Approve Flow Catalog Spec — decided", "run:wf-spec", "tamma://workflow/wf-spec"),
          claim("next", "D15-26 — running (Implement)", "event:42", "tamma://workflow/wf-d15?cursor=42"),
        ],
        {
          stale_items: [
            {
              entity_key: "decision:flow-catalog",
              stale_source_id: "pr-857-body",
              stale_link: "https://github.com/Tam-ma/tamma-desktop/pull/857",
              stale_claim: "Approve Flow Catalog Spec",
              live_source_id: "task:t-1",
              live_link: "tamma://workflow/wf-spec",
              live_state: "decided",
              suggested_action: "Update the PR body: the spec is decided.",
            },
          ],
        },
      ),
    );

    render(RightPane);

    // 1. Live status from the status-answer flow: stale flags and a source link on every line.
    await vi.waitFor(() => expect(screen.getByTestId("overview-status-waiting")).toBeTruthy());
    expect(call).toHaveBeenCalledWith({ op: "workflow_status_answer", project_id: "proj-1" });
    expect(screen.getByTestId("overview-stale-flags")).toHaveTextContent("Stale: Approve Flow Catalog Spec");
    expect(screen.getByTestId("overview-stale-flags")).toHaveTextContent("Update the PR body: the spec is decided.");
    expect(screen.getByTestId("overview-status-waiting")).toHaveTextContent("Confirm deployment window");
    expect(screen.getByTestId("overview-status-waiting")).toHaveTextContent("on You");
    expect(screen.getByTestId("overview-status-done")).toHaveTextContent("Approve Flow Catalog Spec — decided");
    expect(screen.getByTestId("overview-status-next")).toHaveTextContent("Event #42");
    const statusLines = screen.getAllByTestId("overview-status-line");
    expect(statusLines).toHaveLength(3);
    for (const line of statusLines) expect(line.querySelector('[data-testid="overview-source-link"]')).toBeTruthy();
    expect(screen.getByTestId("overview-status-provenance")).toHaveTextContent("event store, decision board, workflow runs");

    // 2. Current tasks by person (you, Tamma's agents) and by role.
    const actors = () => screen.getAllByTestId("overview-user-group").map((g) => g.getAttribute("data-actor"));
    expect(actors()).toEqual(["You", "Tamma"]);
    await fireEvent.click(screen.getByTestId("overview-group-by-role"));
    expect(actors()).toEqual(["Approver", "Developer", "Tester"]);
    expect(screen.getAllByTestId("overview-task-tag").map((el) => el.textContent?.trim())).toContain("Tamma");
    await fireEvent.click(screen.getByTestId("overview-group-by-person"));

    // 3. Status tree with expand/collapse, active path highlight, and icon + text status badges.
    const tree = screen.getByTestId("overview-tree");
    expect(tree).toBeTruthy();
    expect(tree.querySelectorAll('[data-active-path="true"]').length).toBeGreaterThan(0);
    const toggleBtn = screen.getAllByTestId("overview-tree-toggle")[0]!;
    const beforeCount = screen.getAllByTestId("overview-tree-node").length;
    await fireEvent.click(toggleBtn);
    expect(screen.getAllByTestId("overview-tree-node").length).toBeLessThan(beforeCount);

    // 4. Subway queue map: done, "You are here", parallel branches, hover/focus blocked reason.
    expect(screen.getByTestId("subway-you-are-here")).toHaveTextContent("You are here");
    expect(screen.getAllByTestId("subway-branch")).toHaveLength(2);
    const waitingStation = screen
      .getAllByTestId("subway-station")
      .find((el) => el.getAttribute("data-status") === "waiting_on_person");
    expect(waitingStation).toBeTruthy();
    await fireEvent.focus(waitingStation!);
    expect(screen.getByTestId("subway-reason-tooltip")).toHaveTextContent("Waiting for reviewer sign-off");

    // 5. Spec/Design/Plan opens inline inside the right pane.
    const docCards = screen.getAllByTestId("overview-doc-card");
    expect(docCards.length).toBeGreaterThanOrEqual(2);
    const specCard = docCards.find((el) => el.getAttribute("data-doc-type") === "spec")!;
    await fireEvent.click(specCard);
    expect(screen.getByTestId("overview-inline-doc")).toHaveTextContent("Flow catalog specification accepted.");

    // 6. Arabic RTL switches subway map direction to rtl.
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    await vi.waitFor(() => {
      expect(screen.getByTestId("subway-queue-map")).toHaveAttribute("data-direction", "rtl");
    });
  });

  it("rolls up branch statuses accurately", () => {
    expect(rollupStatuses(["done", "done"]).status).toBe("done");
    expect(rollupStatuses(["done", "done"]).pct).toBe(100);
    expect(rollupStatuses(["done", "in_progress", "planned"]).status).toBe("in_progress");
    expect(rollupStatuses(["done", "in_progress", "planned"]).pct).toBe(33);
    expect(rollupStatuses(["done", "blocked"]).status).toBe("blocked");
    expect(rollupStatuses(["done", "waiting_on_person", "in_progress"]).status).toBe("waiting_on_person");
  });

  it("guides the user to Settings when opening a checkpoint or diff route while Diff / PR is hidden", () => {
    const readNotice = () => ui.notice;
    ui.setShowDiffPrTab(false);
    ui.notice = null;
    ui.openCheckpoint("cp-1");
    expect(readNotice()?.message).toContain("Show Diff / PR tab");
    expect(readNotice()?.action?.label).toBe("Open Settings");
    readNotice()?.action?.run();
    expect(ui.settingsOpen).toBe(true);
    expect(ui.settingsSection).toBe("appearance");
    expect(ui.settingsPage).toBe("window");

    ui.closeView();
    ui.notice = null;
    daemon.state.projects = [
      {
        id: "proj-1",
        name: "Demo",
        scratch: false,
        branch: null,
        pr: null,
        status: "idle",
        currentTask: "",
        activeSubThreads: 0,
        pendingDecisions: 0,
        completed: false,
      },
    ];
    expect(applyWorkflowRoute({ route: "workflow", workflowId: "proj-1", view: "pr" }, daemon, ui)).toBe(true);
    expect(ui.rightTab).toBe("overview");
    expect(readNotice()?.message).toContain("Show Diff / PR tab");
  });

  it("places done tasks behind You are here, excludes finished sub-threads from branches, and matches doc types on word boundaries", () => {
    expect(classifyDocType(null, "Linux kernel build")).toBeNull();
    expect(classifyDocType(null, "Inspect logs")).toBeNull();
    expect(classifyDocType("spec", "Flow Catalog")).toBe("spec");
    expect(classifyDocType(null, "UX Design review")).toBe("design");
    expect(classifyDocType("plan", "Implementation plan")).toBe("plan");

    daemon.state.projects = [
      {
        id: "p1",
        name: "P1",
        scratch: false,
        branch: null,
        pr: null,
        status: "running",
        currentTask: "",
        activeSubThreads: 1,
        pendingDecisions: 0,
        completed: false,
      },
    ];
    daemon.state.activeProjectId = "p1";
    daemon.state.tasks = [
      { id: "T-DONE", title: "Already done", status: "done", priority: "high", milestoneId: null, projectId: "p1", source: "linear", url: "", assignee: null, labels: [] },
      { id: "T-NEXT", title: "Upcoming work", status: "todo", priority: "medium", milestoneId: null, projectId: "p1", source: "linear", url: "", assignee: null, labels: [] },
    ];
    daemon.state.workflowRuns = {
      "wf-1": {
        workflowId: "wf-1",
        projectId: "p1",
        definitionId: "adl.feature",
        issueId: "T-CUR",
        source: "local",
        status: "running",
        currentStageId: "implement",
        stages: {
          plan: { stageId: "plan", title: "Plan", status: "done" },
          implement: { stageId: "implement", title: "Implement", status: "running" },
        },
        updatedAt: Date.now(),
      },
    };
    daemon.state.subThreads = [
      { id: "s-done", workflowId: "wf-1", projectId: "p1", agent: "tester", title: "Old finished check", status: "done", lines: [] },
      { id: "s-live", workflowId: "wf-1", projectId: "p1", agent: "developer", title: "Active branch", status: "running", lines: [] },
    ];

    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    const titles = model.subway.stations.map((s) => s.title);
    const curIdx = model.subway.currentIndex;
    expect(titles.indexOf("Already done")).toBeLessThan(curIdx);
    expect(titles.indexOf("Plan")).toBeLessThan(curIdx);
    expect(titles[curIdx]).toBe("Implement");
    expect(titles.indexOf("Upcoming work")).toBeGreaterThan(curIdx);
    expect(model.subway.stations[curIdx]!.branches.map((b) => b.label)).toEqual(["Active branch"]);
  });
});

describe("Overview review fixes (D15-26 round 2)", () => {
  function project(): void {
    daemon.state.projects = [
      { id: "p1", name: "P1", scratch: false, branch: null, pr: null, status: "running", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false },
    ];
    daemon.state.activeProjectId = "p1";
  }

  it("a cancelled run whose current stage still says running is blocked, not in progress, and not on the active path", () => {
    project();
    daemon.state.workflowRuns = {
      "wf-x": {
        workflowId: "wf-x", projectId: "p1", definitionId: "adl.feature", issueId: "X-1", source: "local",
        status: "cancelled", currentStageId: "implement",
        stages: {
          plan: { stageId: "plan", title: "Plan", status: "done" },
          implement: { stageId: "implement", title: "Implement", status: "running" },
        },
        updatedAt: Date.now(),
      },
    };
    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    const runNode = model.tree!.children.flatMap((e) => e.children).find((n) => n.id === "run:wf-x")!;
    expect(runNode.status).toBe("blocked");
    expect(runNode.children.find((c) => c.title === "Implement")!.status).toBe("blocked");
    expect(runNode.children.some((c) => c.onActivePath)).toBe(false);
  });

  it("a stalled coding run shows blocked in the tree, matching the status list and the map", () => {
    project();
    daemon.state.workflowRuns = {
      "wf-s": {
        workflowId: "wf-s", projectId: "p1", definitionId: "adl.feature", issueId: "S-1", source: "local",
        status: "running", currentStageId: "implement", codingStalled: { kind: "stall", step: "implement" },
        stages: { implement: { stageId: "implement", title: "Implement", status: "running" } },
        updatedAt: Date.now(),
      },
    } as unknown as typeof daemon.state.workflowRuns;
    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    const runNode = model.tree!.children.flatMap((e) => e.children).find((n) => n.id === "run:wf-s")!;
    expect(runNode.status).toBe("blocked");
    expect(model.subway.stations[model.subway.currentIndex]!.status).toBe("blocked");
  });

  it("a run waiting for the flow store is Tamma's wait, said in words, never its code or \"switched off\" for a switch it can't read", () => {
    project();
    for (const [waitingForFlow, reason, says] of [
      [{ run: "coding", store: "switch" }, "flow_switch_unreadable", "Tamma can't read whether coding is switched on in its flow store at the moment."],
      [{ run: "debug", store: "switch" }, "flow_switch_unreadable", "Tamma can't read whether debugging is switched on in its flow store at the moment."],
      [{ run: "coding" }, "flow_turned_off", "Coding is switched off in Tamma's flow store at the moment."],
    ] as const) {
      daemon.state.workflowRuns = {
        "wf-f": {
          workflowId: "wf-f", projectId: "p1", definitionId: "adl.feature", issueId: "F-1", source: "local",
          status: "waiting", currentStageId: "implement", reason, waitingForFlow,
          stages: { implement: { stageId: "implement", title: "Implement", status: "running" } },
          updatedAt: Date.now(),
        },
      } as unknown as typeof daemon.state.workflowRuns;
      const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
      const runNode = model.tree!.children.flatMap((e) => e.children).find((n) => n.id === "run:wf-f")!;
      expect(runNode.status, reason).toBe("in_progress");
      expect(runNode.reason, reason).toContain(says);
      expect(runNode.reason, reason).not.toContain(reason);
      if (waitingForFlow.store === "switch") expect(runNode.reason).not.toContain("switched off");
    }
  });

  it("uses the live sub-thread overlay, so a thread waiting on your approval shows as waiting", () => {
    project();
    const sub = { id: "s1", workflowId: "", projectId: "p1", agent: "developer", title: "Edit files", status: "running" as const, lines: [] };
    daemon.state.subThreads = [sub];
    const model = buildOverviewModel({
      state: daemon.state, approvals: [], lawhEnabled: false,
      subThreads: [{ ...sub, status: "waiting" }],
    });
    const dev = model.byRole.find((g) => g.actor === "Developer")!;
    expect(dev.tasks[0]!.status).toBe("waiting_on_person");
  });

  it("parallel branches belong to the active run, never repeat the station's own thread, and rejoin at the next station", () => {
    project();
    daemon.state.tasks = [
      { id: "T-NEXT", title: "Upcoming work", status: "todo", priority: "medium", milestoneId: null, projectId: "p1", source: "linear", url: "", assignee: null, labels: [] },
    ];
    daemon.state.workflowRuns = {
      "wf-1": {
        workflowId: "wf-1", projectId: "p1", definitionId: "adl.feature", issueId: "T-CUR", source: "local",
        status: "running", currentStageId: "implement",
        stages: { implement: { stageId: "implement", title: "Implement", status: "running" } },
        updatedAt: Date.now(),
      },
    };
    daemon.state.subThreads = [
      { id: "own", workflowId: "wf-1", projectId: "p1", agent: "developer", title: "Implement", status: "running", lines: [] },
      { id: "par", workflowId: "wf-1", projectId: "p1", agent: "tester", title: "Write tests", status: "running", lines: [] },
      { id: "other", workflowId: "wf-other", projectId: "p1", agent: "reviewer", title: "Other run", status: "running", lines: [] },
    ];
    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    const cur = model.subway.currentIndex;
    const branches = model.subway.stations[cur]!.branches;
    expect(branches.map((b) => b.label)).toEqual(["Write tests"]);
    expect(model.subway.stations[cur + 1]!.title).toBe("Upcoming work");
    expect(branches[0]!.rejoinIndex).toBe(cur + 1);
  });

  it("approvals are the person's tasks; a status line opens its source, and one with nowhere to go is plain text", async () => {
    project();
    daemon.approvals = [
      { turnId: "turn-1", requestId: "req-1", toolName: "write_file", summary: "Write config", projectId: "p1" },
    ] as unknown as typeof daemon.approvals;
    const model = buildOverviewModel({ state: daemon.state, approvals: daemon.approvals, lawhEnabled: false });
    expect(model.byUser.find((g) => g.kind === "person")!.tasks[0]!.target.kind).toBe("inbox");
    expect(model.byRole.map((g) => g.actor)).toEqual(["Approver"]);

    answerStatus(
      statusAnswer("p1", [
        claim("waiting", "Write config — awaiting approval", "thread:m-1", "tamma://inbox", "You"),
        claim("other", "Old note", "external-1", "event:#3"),
      ]),
    );
    render(RightPane);
    await vi.waitFor(() => expect(screen.getByTestId("overview-status-waiting")).toBeTruthy());
    const link = screen.getAllByTestId("overview-source-link").find((el) => el.textContent?.trim() === "Thread")!;
    await fireEvent.click(link);
    expect(ui.view).toBe("inbox");
    // A link Desktop can't open is plain text, not a dead button.
    expect(screen.getAllByTestId("overview-source-label").some((el) => el.textContent?.trim() === "Record")).toBe(true);
  });

  it("a pending decision marks the project as waiting on a person and is the project's target", () => {
    project();
    daemon.state.milestones = [{ id: "m1", name: "Epic", projectId: "p1", targetDate: null, progress: 0 }];
    daemon.state.tasks = [
      { id: "S-1", title: "Story", status: "todo", priority: "medium", milestoneId: "m1", projectId: "p1", source: "linear", url: "", assignee: null, labels: [] },
    ];
    daemon.state.decisions = [
      { id: "task-d1", title: "Approve plan", status: "pending", source: "task", projectId: "p1", url: "", summary: "" },
    ] as unknown as typeof daemon.state.decisions;
    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    expect(model.tree!.status).toBe("waiting_on_person");
    expect(model.tree!.target).toEqual({ kind: "decision", decisionId: "task-d1" });
  });

  it("without Lawh, a pending decision still auto-opens the pane, on Overview", () => {
    setLawh(false);
    ui.autoOpen = true;
    ui.rightOpen = false;
    ui.attention("lawh");
    expect(ui.rightOpen).toBe(true);
    expect(ui.rightTab).toBe("overview");
  });

  it("a document card shows the body that document_get returns inside its envelope, and drops a late answer for a closed preview", async () => {
    project();
    daemon.connection.phase = "connected";
    daemon.state.workflowRuns = {
      "wf-d": {
        workflowId: "wf-d", projectId: "p1", definitionId: "adl.feature", issueId: "D-1", source: "local",
        status: "running", currentStageId: "spec",
        stages: { spec: { stageId: "spec", title: "Spec", status: "running", documentId: "doc-spec" } },
        updatedAt: Date.now(),
      },
    } as unknown as typeof daemon.state.workflowRuns;
    const resolvers: ((v: unknown) => void)[] = [];
    vi.spyOn(daemon, "call").mockImplementation(((req: { op: string }) => {
      if (req.op === "document_get") return new Promise((r) => resolvers.push(r));
      return Promise.resolve(null);
    }) as unknown as typeof daemon.call);

    render(RightPane);
    await fireEvent.click(screen.getAllByTestId("overview-doc-card")[0]!);
    expect(resolvers.length).toBe(1);
    resolvers[0]!({ envelope: { documentId: "doc-spec", documentType: "spec", revision: 1, body: { summary: "The spec says hello." } } });
    await vi.waitFor(() => expect(screen.getByTestId("overview-inline-doc")).toHaveTextContent("The spec says hello."));

    // Opening a second document while the first is still loading: the first answer arrives late
    // and must not replace the second document's text.
    await fireEvent.click(screen.getByTestId("overview-inline-doc-close"));
    await fireEvent.click(screen.getAllByTestId("overview-doc-card")[0]!);
    await fireEvent.click(screen.getAllByTestId("overview-doc-card")[0]!);
    expect(resolvers.length).toBe(3);
    resolvers[2]!({ envelope: { body: { summary: "The newest answer." } } });
    await vi.waitFor(() => expect(screen.getByTestId("overview-inline-doc")).toHaveTextContent("The newest answer."));
    resolvers[1]!({ envelope: { body: { summary: "Too late." } } });
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.getByTestId("overview-inline-doc")).toHaveTextContent("The newest answer.");
    expect(screen.getByTestId("overview-inline-doc")).not.toHaveTextContent("Too late.");
  });

  it("a story the tracker marks done stays done when its newest run failed", () => {
    project();
    daemon.state.milestones = [{ id: "m1", name: "Epic", projectId: "p1", targetDate: null, progress: 0 }];
    daemon.state.tasks = [
      { id: "S-1", title: "Story", status: "done", priority: "medium", milestoneId: "m1", projectId: "p1", source: "linear", url: "", assignee: null, labels: [] },
    ];
    daemon.state.workflowRuns = {
      "wf-f": {
        workflowId: "wf-f", projectId: "p1", definitionId: "adl.feature", issueId: "S-1", source: "local",
        status: "failed", currentStageId: "implement",
        stages: { implement: { stageId: "implement", title: "Implement", status: "failed" } },
        updatedAt: Date.now(),
      },
    } as unknown as typeof daemon.state.workflowRuns;
    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    const story = model.tree!.children.flatMap((e) => e.children).find((n) => n.id === "story:S-1")!;
    expect(story.status).toBe("done");
  });

  it("a completed run whose last stage still says running shows that stage done", () => {
    project();
    daemon.state.milestones = [{ id: "m1", name: "Epic", projectId: "p1", targetDate: null, progress: 0 }];
    daemon.state.tasks = [
      { id: "S-2", title: "Story", status: "in_progress", priority: "medium", milestoneId: "m1", projectId: "p1", source: "linear", url: "", assignee: null, labels: [] },
    ];
    daemon.state.workflowRuns = {
      "wf-c": {
        workflowId: "wf-c", projectId: "p1", definitionId: "adl.feature", issueId: "S-2", source: "local",
        status: "completed", currentStageId: "ship",
        stages: {
          plan: { stageId: "plan", title: "Plan", status: "done" },
          ship: { stageId: "ship", title: "Ship", status: "running" },
        },
        updatedAt: Date.now(),
      },
    } as unknown as typeof daemon.state.workflowRuns;
    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    const story = model.tree!.children.flatMap((e) => e.children).find((n) => n.id === "story:S-2")!;
    expect(story.status).toBe("done");
    expect(story.children.find((c) => c.title === "Ship")!.status).toBe("done");
  });
});

describe("Overview status from status-answer, tasks by person and role (D15-26 gaps)", () => {
  function project(): void {
    daemon.state.projects = [
      { id: "p1", name: "P1", scratch: false, branch: null, pr: null, status: "running", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false },
    ];
    daemon.state.activeProjectId = "p1";
  }

  const run = (id: string, definitionId: string, status: "running" | "completed" = "running") => ({
    workflowId: id, projectId: "p1", definitionId, issueId: `I-${id}`, source: "local" as const,
    status, currentStageId: "implement",
    stages: { implement: { stageId: "implement", title: "Implement", status: status === "completed" ? ("done" as const) : ("running" as const) } },
    updatedAt: Date.now(),
  });

  it("a status check's own run is never shown as work, and never makes the Overview ask again", () => {
    project();
    daemon.state.workflowRuns = { "wf-work": run("wf-work", "adl.feature"), "wf-status": run("wf-status", "status-answer", "completed") };
    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    const ids = JSON.stringify([model.tree, model.subway, model.byUser, model.byRole]);
    expect(ids).toContain("wf-work");
    expect(ids).not.toContain("wf-status");

    const before = overviewStatusFingerprint(daemon.state, [], "p1");
    daemon.state.workflowRuns = { ...daemon.state.workflowRuns, "wf-status-2": run("wf-status-2", "adl.status-answer") };
    expect(overviewStatusFingerprint(daemon.state, [], "p1")).toBe(before);
    daemon.state.workflowRuns = { ...daemon.state.workflowRuns, "wf-work": run("wf-work", "adl.feature", "completed") };
    expect(overviewStatusFingerprint(daemon.state, [], "p1")).not.toBe(before);
  });

  it("asks once on open, again only after the project's records change and settle, never on a timer", async () => {
    vi.useFakeTimers();
    try {
      project();
      daemon.state.workflowRuns = { "wf-work": run("wf-work", "adl.feature") };
      const call = answerStatus(statusAnswer("p1", [claim("next", "I-wf-work — running", "run:wf-work", "tamma://workflow/wf-work")]));
      render(RightPane);
      await vi.advanceTimersByTimeAsync(0);
      expect(call).toHaveBeenCalledTimes(1);

      // Nothing changed: no polling.
      await vi.advanceTimersByTimeAsync(60_000);
      expect(call).toHaveBeenCalledTimes(1);

      // A status check's own run lands: still no ask.
      daemon.state.workflowRuns = { ...daemon.state.workflowRuns, "wf-status": run("wf-status", "status-answer", "completed") };
      await vi.advanceTimersByTimeAsync(5_000);
      expect(call).toHaveBeenCalledTimes(1);

      // The status check's own sub-threads land (seqs 350-375 of the benchmark run): still no ask.
      daemon.state.subThreads = [
        ...daemon.state.subThreads,
        ...["classify", "gather", "reconcile", "answer", "fix-stale"].map((step) => ({
          id: `wf-status:${step}`, projectId: "p1", workflowId: "wf-status", status: "done" as const,
          agent: "Tamma", title: step, lines: [],
        })),
      ];
      await vi.advanceTimersByTimeAsync(5_000);
      expect(call).toHaveBeenCalledTimes(1);

      // The work moves on: one ask once the records settle.
      daemon.state.workflowRuns = { ...daemon.state.workflowRuns, "wf-work": run("wf-work", "adl.feature", "completed") };
      await vi.advanceTimersByTimeAsync(1_000);
      expect(call).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(1_000);
      expect(call).toHaveBeenCalledTimes(2);

      // "Check again" asks at once.
      await fireEvent.click(screen.getByTestId("overview-status-refresh"));
      expect(call).toHaveBeenCalledTimes(3);
    } finally {
      vi.useRealTimers();
    }
  });

  it("says when it is checking, says why a check failed and offers to retry, and lists sources it couldn't read", async () => {
    project();
    let release: (v: unknown) => void = () => {};
    const call = answerStatus(() => new Promise((r) => (release = r)));
    render(RightPane);
    await vi.waitFor(() => expect(screen.getByTestId("overview-status-checking")).toHaveTextContent("Checking live sources"));
    release(statusAnswer("p1", [], { sources_unread: ["tracker issues"], notes: ["Searched the newest 200 events only."] }));
    await vi.waitFor(() => expect(screen.getByTestId("overview-status-empty")).toBeTruthy());
    expect(screen.getByTestId("overview-status-unread")).toHaveTextContent("Couldn't read: \u2068tracker issues\u2069");
    expect(screen.getByTestId("overview-status-note")).toHaveTextContent("Searched the newest 200 events only.");

    call.mockImplementation(async () => {
      throw { code: "DAEMON.RPC_ERROR", message: "unknown method workflow.status_answer" };
    });
    await fireEvent.click(screen.getByTestId("overview-status-refresh"));
    await vi.waitFor(() => expect(screen.getByTestId("overview-status-error")).toHaveTextContent("unknown method workflow.status_answer"));
    expect(screen.queryByTestId("overview-status-empty")).toBeNull();
  });

  it("a tracker assignee who is a work role is Tamma's agent; anyone else is a person on the team", () => {
    project();
    const task = (id: string, assignee: string | null) => ({
      id, title: `Task ${id}`, status: "in_progress" as const, priority: "medium" as const, milestoneId: null, projectId: "p1",
      source: "linear" as const, url: "", assignee, labels: [],
    });
    daemon.state.tasks = [task("A", "Developer"), task("B", "Layla"), task("C", "you"), task("D", null)];
    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    expect(model.byUser.map((g) => [g.actor, g.kind])).toEqual([
      ["You", "person"],
      ["Layla", "person"],
      ["Unassigned", "person"],
      ["Tamma", "agent"],
    ]);
    expect(model.byRole.map((g) => g.actor)).toEqual(["Assignee", "Unassigned", "Developer"]);
    expect(model.byUser.find((g) => g.actor === "Tamma")!.tasks[0]!.tag).toBe("Developer");
    expect(model.byRole.find((g) => g.actor === "Assignee")!.tasks.map((t) => t.tag)).toEqual(["Layla", "You"]);
  });

  it("an assignee named for a former role reads as Tamma's agent in its canonical role; team aliases stay people", () => {
    project();
    const task = (id: string, assignee: string) => ({
      id, title: `Task ${id}`, status: "in_progress" as const, priority: "medium" as const, milestoneId: null, projectId: "p1",
      source: "linear" as const, url: "", assignee, labels: [],
    });
    daemon.state.tasks = [
      // Former kinds of work: "Writer" is the tech writer now; "Lead" stood for two roles and names none.
      task("W", "Writer"), task("T", "tech-writer"), task("L", "Lead"),
      // New canonical roles: an unambiguous one is the agent; a team's shared alias is a person.
      task("P", "Product Owner"), task("S", "Support"), task("O", "DevOps"), task("R", "SRE"), task("B", "DBA"),
      // A name that is also a JavaScript object member is a person like any other.
      task("C", "constructor"), task("X", "toString"),
    ];
    daemon.state.workflowRuns = { "wf-work": run("wf-work", "adl.feature") };
    // A sub-thread still named for the former role joins the same role group.
    daemon.state.subThreads = [{ id: "s-w", workflowId: "wf-docs", projectId: "p1", agent: "writer", title: "Docs", status: "running", lines: [] }];
    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    const people = model.byUser.filter((g) => g.kind === "person").map((g) => g.actor).sort();
    expect(people).toEqual(["DBA", "DevOps", "Lead", "SRE", "Support", "constructor", "toString"]);
    const agent = model.byUser.find((g) => g.actor === "Tamma")!;
    expect(agent.tasks.map((t) => t.tag).sort()).toEqual(["Orchestrator", "Product owner", "Tech writer", "Tech writer", "Tech writer"]);
    // One group per canonical role, however the tracker wrote it; the run with no sub-thread is the Orchestrator's.
    const roles = model.byRole.filter((g) => g.kind === "agent").map((g) => [g.actor, g.tasks.length]);
    expect(roles.sort()).toEqual([["Orchestrator", 1], ["Product owner", 1], ["Tech writer", 3]]);
  });

  it("isolates mixed-direction titles in Arabic, in attributes as well as in text", async () => {
    project();
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    daemon.state.workflowRuns = { "wf-work": { ...run("wf-work", "adl.feature"), issueId: "D15-26 · خطة" } };
    answerStatus(statusAnswer("p1", [claim("next", "D15-26 · خطة — running", "run:wf-work", "tamma://workflow/wf-work")]));
    render(RightPane);
    await vi.waitFor(() => expect(screen.getByTestId("overview-status-next")).toBeTruthy());
    const statement = screen.getByTestId("overview-status-next").querySelector('[data-testid="overview-status-text"]')!;
    expect(statement).toHaveTextContent("D15-26 · خطة — running");
    // Its own bidi paragraph, so a wrapped English line keeps its order in Arabic.
    expect(statement).toHaveAttribute("dir", "auto");
    const titled = Array.from(document.querySelectorAll('[data-testid="overview-tab"] [title]')).map((el) => el.getAttribute("title") ?? "");
    const mixed = titled.filter((t) => t.includes("خطة"));
    expect(mixed.length).toBeGreaterThan(0);
    for (const t of mixed) expect(t.startsWith("\u2068") && t.endsWith("\u2069")).toBe(true);
  });

  it("asks only once Tamma is connected, and retries a failed ask when the records change", async () => {
    vi.useFakeTimers();
    try {
      project();
      daemon.connection.phase = "connecting";
      daemon.state.workflowRuns = { "wf-work": run("wf-work", "adl.feature") };
      let fail = true;
      const call = answerStatus(async () => {
        if (fail) throw { code: "DAEMON.UNAVAILABLE", message: "Tamma isn't running" };
        return statusAnswer("p1", [claim("next", "I-wf-work — running", "run:wf-work", "tamma://workflow/wf-work")]);
      });
      render(RightPane);
      await vi.advanceTimersByTimeAsync(0);
      expect(call).not.toHaveBeenCalled();

      daemon.connection.phase = "connected";
      await vi.advanceTimersByTimeAsync(0);
      expect(call).toHaveBeenCalledTimes(1);
      expect(screen.getByTestId("overview-status-error")).toBeTruthy();

      fail = false;
      daemon.state.workflowRuns = { ...daemon.state.workflowRuns, "wf-work": run("wf-work", "adl.feature", "completed") };
      // Not at once: a failed check backs off before it asks again.
      await vi.advanceTimersByTimeAsync(STATUS_RECHECK_DELAY_MS);
      expect(call).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(STATUS_BACKOFF_MS);
      expect(call).toHaveBeenCalledTimes(2);
      expect(screen.queryByTestId("overview-status-error")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("reopening the Overview asks again once its answer is stale, not before", async () => {
    vi.useFakeTimers();
    try {
      project();
      const call = answerStatus(statusAnswer("p1", [claim("done", "I-1 — completed", "run:wf-1", "tamma://workflow/wf-1")]));
      render(RightPane);
      await vi.advanceTimersByTimeAsync(0);
      expect(call).toHaveBeenCalledTimes(1);
      cleanup();

      await vi.advanceTimersByTimeAsync(STATUS_STALE_AFTER_MS - 60_000);
      render(RightPane);
      await vi.advanceTimersByTimeAsync(0);
      expect(call).toHaveBeenCalledTimes(1);
      cleanup();

      await vi.advanceTimersByTimeAsync(60_000);
      render(RightPane);
      await vi.advanceTimersByTimeAsync(0);
      expect(call).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("a check that did not finish keeps the last good answer and says so, never 'no live work'", async () => {
    project();
    const good = statusAnswer("p1", [claim("waiting", "Approve plan — pending", "task:t-1", "tamma://workflow/wf-card", "You")]);
    const call = answerStatus(good);
    render(RightPane);
    await vi.waitFor(() => expect(screen.getByTestId("overview-status-waiting")).toBeTruthy());

    call.mockImplementation(async () => ({ ...good, workflow_id: "wf-failed", status: "failed", claims: [] }) as never);
    await fireEvent.click(screen.getByTestId("overview-status-refresh"));
    await vi.waitFor(() => expect(screen.getByTestId("overview-status-error")).toHaveTextContent("The last status check didn't finish."));
    expect(screen.getByTestId("overview-status-waiting")).toHaveTextContent("Approve plan — pending");
    expect(screen.queryByTestId("overview-status-empty")).toBeNull();
    // The unfinished run can be opened.
    expect(screen.getByTestId("overview-status-failed-run")).toBeTruthy();

    call.mockImplementation(async () => {
      throw { code: "STATUS_ANSWER.INCOMPLETE", message: "x" };
    });
    await fireEvent.click(screen.getByTestId("overview-status-refresh"));
    await vi.waitFor(() => expect(screen.getByTestId("overview-status-error")).toHaveTextContent("The last status check didn't finish."));
    expect(screen.getByTestId("overview-status-waiting")).toBeTruthy();
    // Without the run's id there is nothing to open.
    expect(screen.queryByTestId("overview-status-failed-run")).toBeNull();
  });

  it("a real daemon's 'did not finish' error still offers to open the run it left", async () => {
    project();
    // tammad's error, as the shell's `client_error` passes it on: the stable code plus only the
    // allow-listed run id and state (see `an_unfinished_status_check_keeps_its_code` in daemon_ops.rs).
    const call = answerStatus(async () => {
      throw { code: "STATUS_ANSWER.INCOMPLETE", message: "The status check did not finish (the run is running).", details: { workflow_id: "wf-stopped", status: "running" } };
    });
    render(RightPane);
    await vi.waitFor(() => expect(screen.getByTestId("overview-status-error")).toHaveTextContent("The last status check didn't finish."));
    expect(call).toHaveBeenCalledTimes(1);
    expect(statusAnswers.get("p1")!.error).toEqual({ kind: "incomplete", workflowId: "wf-stopped" });
    expect(screen.getByTestId("overview-status-failed-run")).toBeTruthy();
  });

  it("a check that failed because Tamma dropped is retried once its back-off ends, after a quick reconnect", async () => {
    vi.useFakeTimers();
    try {
      project();
      daemon.state.workflowRuns = { "wf-work": run("wf-work", "adl.feature") };
      let fail = true;
      const call = answerStatus(async () => {
        if (fail) throw { code: "DAEMON.NOT_CONNECTED", message: "Tamma isn't connected" };
        return statusAnswer("p1", []);
      });
      render(RightPane);
      await vi.advanceTimersByTimeAsync(0);
      expect(call).toHaveBeenCalledTimes(1);
      expect(screen.getByTestId("overview-status-error")).toBeTruthy();

      // Tamma drops and comes back within the back-off; nothing else changes.
      daemon.connection.phase = "connecting";
      await vi.advanceTimersByTimeAsync(2_000);
      fail = false;
      daemon.connection.phase = "connected";
      await vi.advanceTimersByTimeAsync(0);
      expect(call).toHaveBeenCalledTimes(1);

      await vi.advanceTimersByTimeAsync(STATUS_BACKOFF_MS - 2_000);
      expect(call).toHaveBeenCalledTimes(2);
      expect(screen.queryByTestId("overview-status-error")).toBeNull();
      // A good answer: no more asks with nothing changing.
      await vi.advanceTimersByTimeAsync(60_000);
      expect(call).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("records that change during the first check are asked about once it answers", async () => {
    vi.useFakeTimers();
    try {
      project();
      daemon.state.workflowRuns = { "wf-work": run("wf-work", "adl.feature") };
      let release: (v: unknown) => void = () => {};
      const call = answerStatus(() => new Promise((r) => (release = r)));
      render(RightPane);
      await vi.advanceTimersByTimeAsync(0);
      expect(call).toHaveBeenCalledTimes(1);

      // The work moves on while the first (cold) check is still out.
      daemon.state.workflowRuns = { ...daemon.state.workflowRuns, "wf-work": run("wf-work", "adl.feature", "completed") };
      await vi.advanceTimersByTimeAsync(5_000);
      expect(call).toHaveBeenCalledTimes(1);

      release(statusAnswer("p1", []));
      await vi.advanceTimersByTimeAsync(STATUS_RECHECK_DELAY_MS);
      expect(call).toHaveBeenCalledTimes(2);
      release(statusAnswer("p1", []));
      await vi.advanceTimersByTimeAsync(60_000);
      expect(call).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("while the check keeps failing, changing records neither skip the debounce nor ask each time", async () => {
    vi.useFakeTimers();
    try {
      project();
      daemon.state.workflowRuns = { "wf-work": run("wf-work", "adl.feature") };
      const call = answerStatus(async () => {
        throw { code: "DAEMON.UNAVAILABLE", message: "down" };
      });
      render(RightPane);
      await vi.advanceTimersByTimeAsync(0);
      expect(call).toHaveBeenCalledTimes(1);

      // Five changes, each a second apart.
      for (let i = 0; i < 5; i++) {
        daemon.state.workflowRuns = { ...daemon.state.workflowRuns, [`wf-more-${i}`]: run(`wf-more-${i}`, "adl.feature") };
        await vi.advanceTimersByTimeAsync(1_000);
      }
      // No ask per change: the first failure's back-off still holds.
      expect(call).toHaveBeenCalledTimes(1);
      // One ask once it ends (ten seconds after the first failure), for all five changes.
      await vi.advanceTimersByTimeAsync(STATUS_BACKOFF_MS - 5_000 - 1);
      expect(call).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(1);
      expect(call).toHaveBeenCalledTimes(2);
      // With nothing changing, it is retried after a back-off that doubles with each failure.
      await vi.advanceTimersByTimeAsync(2 * STATUS_BACKOFF_MS - 1);
      expect(call).toHaveBeenCalledTimes(2);
      await vi.advanceTimersByTimeAsync(1);
      expect(call).toHaveBeenCalledTimes(3);
      await vi.advanceTimersByTimeAsync(4 * STATUS_BACKOFF_MS - 1);
      expect(call).toHaveBeenCalledTimes(3);
      await vi.advanceTimersByTimeAsync(1);
      expect(call).toHaveBeenCalledTimes(4);
    } finally {
      vi.useRealTimers();
    }
  });

  it("names the sources it checked in the reader's language", async () => {
    project();
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    answerStatus(statusAnswer("p1", [claim("done", "I-1 — completed", "run:wf-1", "tamma://workflow/wf-1")]));
    render(RightPane);
    await vi.waitFor(() => expect(screen.getByTestId("overview-status-provenance")).toHaveTextContent("سجل الأحداث"));
    expect(screen.getByTestId("overview-status-provenance")).not.toHaveTextContent("event store");
  });

  it("one role is one group however its name is written", () => {
    project();
    const sub = (id: string, agent: string) => ({ id, workflowId: "wf-x", projectId: "p1", agent, title: `Work ${id}`, status: "running" as const, lines: [] });
    daemon.state.subThreads = [sub("a", "UX Designer"), sub("b", "ux_designer"), sub("c", "ux-designer"), sub("d", "Researcher"), sub("e", "researcher")];
    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    expect(model.byRole.map((g) => [g.actor, g.tasks.length])).toEqual([
      ["Researcher", 2],
      [i18n.t("roles.ux_designer"), 3],
    ]);
  });

  it("a tracker task is never dropped for sharing a title with a thread", () => {
    project();
    daemon.state.subThreads = [{ id: "s1", workflowId: "wf-x", projectId: "p1", agent: "developer", title: "Fix login", status: "running", lines: [] }];
    const task = (id: string) => ({ id, title: "Fix login", status: "in_progress" as const, priority: "medium" as const, milestoneId: null, projectId: "p1", source: "linear" as const, url: "", assignee: "Developer", labels: [] });
    daemon.state.tasks = [task("T-1"), task("T-2")];
    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    const ids = model.byUser.find((g) => g.actor === "Tamma")!.tasks.map((t) => t.id);
    // The thread and the tracker task both show; a second tracker task of the same title is one row.
    expect(ids).toEqual(["u-sub-s1", "u-task-T-1"]);
  });

  it("truncated titles are their own bidi paragraph, so an English title loses its end, not its start, in Arabic", async () => {
    project();
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    daemon.state.workflowRuns = { "wf-work": run("wf-work", "adl.feature") };
    daemon.state.subThreads = [{ id: "s1", workflowId: "wf-work", projectId: "p1", agent: "developer", title: "A long English thread title", status: "running", lines: [] }];
    answerStatus(statusAnswer("p1", []));
    render(RightPane);
    const truncated = Array.from(document.querySelectorAll('[data-testid="overview-tab"] .truncate'));
    const titled = truncated.filter((el) => el.hasAttribute("title"));
    expect(titled.length).toBeGreaterThan(0);
    for (const el of titled) expect(el.getAttribute("dir")).toBe("auto");
  });
});

describe("Overview: a run waiting on its own coding run (benchmark s1, run wf-01a2a30f)", () => {
  const WF = "wf-01a2a30f-78e3-774b-8722-d6cd03efeb7b";
  const ISSUE = "local-01a2a30f-78e3-774b-8722-d6cead45c8bd";
  const WAITING_REASON = "Waiting for approval or input";
  type Node = { id: string; status: string; children: Node[] };
  type Model = ReturnType<typeof buildOverviewModel>;

  function findNode(node: Node | null, id: string): Node | undefined {
    if (!node) return undefined;
    if (node.id === id) return node;
    for (const c of node.children) {
      const hit = findNode(c, id);
      if (hit) return hit;
    }
    return undefined;
  }

  /** An event after the recorded ones, in their shape (same run, same project). */
  let nextSeq = 9000;
  function ev(type: string, payload: Record<string, unknown>): StoredEvent {
    const seq = String(++nextSeq);
    return {
      seq, type, payload, event_id: `test-${seq}`, schema_version: 1, correlation_id: `test-${seq}`,
      recorded_at: "2026-12-23T13:30:00.000Z",
      tags: [{ key: "projectId", value: "default" }, { key: "workflowId", value: WF }],
    };
  }
  const runWaiting = (payload: Record<string, unknown>) =>
    ev("WORKFLOW.RUN.WAITING", {
      definition_id: "adl.issue-to-pr", generation: 1, issue_id: ISSUE, origin: "orchestrator", project_id: "default",
      stage_id: "implement", status: "waiting", workflow_id: WF, ...payload,
    });
  const stageSub = (payload: Record<string, unknown>) =>
    ev("SUBTHREAD.STATUS.CHANGED", {
      agent: "developer", projectId: "default", subThreadId: `${WF}:implement`, title: "Implement", workflowId: WF, ...payload,
    });
  const codingRun = (type: string, payload: Record<string, unknown>) =>
    ev(type, { runId: "cod-01a2a314-ebeb-7532-b1c7-0e839e647d82", kind: "coding", projectId: "default", workId: WF, status: "active", ...payload });

  const CODING_WAIT = [RUN_STARTED_1175, STAGE_STARTED_IMPLEMENT_8116, RUN_WAITING_CODING_8154, SUBTHREAD_CODING_8155];

  /** Replays the events; `linked` files the run's issue as a story of an epic, as a tracker would. */
  function replay(events: StoredEvent[], linked = true) {
    daemon.state = initialDaemonState();
    daemon.state.activeProjectId = "default";
    if (linked) {
      daemon.state.milestones = [{ id: "m1", name: "Epic", projectId: "default", targetDate: null, progress: 0 }];
      daemon.state.tasks = [
        { id: ISSUE, title: "Story", status: "in_progress", priority: "medium", milestoneId: "m1", projectId: "default", source: "linear", url: "", assignee: null, labels: [] },
      ];
    }
    applyStoredEvents(daemon.state, events, false, []);
  }
  const model = (subThreads?: SubThread[]) => buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false, ...(subThreads ? { subThreads } : {}) });

  /** The stage, its subway station, its story and its epic. */
  function shown(m: Model, stageId = "implement") {
    const station = m.subway.stations.find((s) => s.id === `st:${WF}:${stageId}`)!;
    return {
      stage: findNode(m.tree, `stage:${WF}:${stageId}`)?.status,
      station: station.status,
      story: findNode(m.tree, `story:${ISSUE}`)?.status,
      epic: findNode(m.tree, "epic:m1")?.status,
      reason: station.reason,
    };
  }
  const working = { stage: "in_progress", station: "in_progress", story: "in_progress", epic: "in_progress", reason: undefined };
  const waitingOnYou = { stage: "waiting_on_person", station: "waiting_on_person", story: "waiting_on_person", epic: "waiting_on_person", reason: WAITING_REASON };

  it("is in progress, not waiting on you, in the tree and on the subway (seqs 8154, 8155)", () => {
    replay(CODING_WAIT);
    expect(daemon.state.workflowRuns[WF]?.codingWait).toEqual({ kind: "coding", step: "start" });
    const m = model();
    expect(shown(m)).toEqual(working);
    expect(m.subway.stations.find((s) => s.id === `st:${WF}:implement`)!.isCurrent).toBe(true);
    expect(JSON.stringify([m.tree, m.subway])).not.toContain("waiting_on_person");

    // Not filed under a tracker task, the run is its own story.
    replay(CODING_WAIT, false);
    const unlinked = model();
    expect(findNode(unlinked.tree, `stage:${WF}:implement`)?.status).toBe("in_progress");
    expect(findNode(unlinked.tree, `run:${WF}`)?.status).toBe("in_progress");
    expect(JSON.stringify([unlinked.tree, unlinked.subway])).not.toContain("waiting_on_person");
  });

  it("waits on you once tammad says the stage waits on the person, though the run still waits on coding", () => {
    replay([...CODING_WAIT, stageSub({ status: "waiting", waitingOn: "person" })]);
    expect(daemon.state.workflowRuns[WF]?.codingWait).toBeDefined();
    expect(shown(model())).toEqual(waitingOnYou);
  });

  it("waits on you while a live tool approval of its coding run is open", () => {
    replay(CODING_WAIT);
    const approvals = [{ projectId: "default", subThreadId: `${WF}:coding` }];
    // As `daemon.projectSubThreads` gives them to the Overview.
    const subs = daemon.state.subThreads.map((s) =>
      subThreadWaitsOnApproval(s, daemon.state.workflowRuns, approvals) ? { ...s, status: "waiting" as const } : s,
    );
    expect(shown(model(subs))).toEqual(waitingOnYou);
    expect(shown(model())).toEqual(working);
  });

  it("a question held for the Orchestrator works on, until the person gets it", () => {
    // The coding run's question is held: the stage still works (tammad says so too).
    replay([
      ...CODING_WAIT,
      codingRun("DEVRUN.RUN.WAITING", { stage: "red", reasonCode: "repeating", heldFor: "orchestrator" }),
      stageSub({ status: "running", waitingOn: "coding" }),
    ]);
    expect(shown(model())).toEqual(working);

    // The Orchestrator gives it to the person.
    applyStoredEvents(daemon.state, [
      stageSub({ status: "waiting", waitingOn: "person" }),
      codingRun("DEVRUN.RUN.WAITING", { stage: "red", reasonCode: "repeating", askedBy: "orchestrator" }),
    ], false, []);
    expect(shown(model())).toEqual({ ...waitingOnYou, reason: expect.stringMatching(/^Needs your answer on \W*red\W*$/) });

    // A stopped run's card held for the Orchestrator: the run works on.
    applyStoredEvents(daemon.state, [
      codingRun("DEVRUN.RUN.ESCALATED", { stage: "red", status: "escalated" }),
      runWaiting({ gate: "escalation", waiting_on: "orchestrator", held_for: "orchestrator" }),
      stageSub({ status: "running", waitingOn: "orchestrator" }),
    ], false, []);
    expect(daemon.state.workflowRuns[WF]?.heldForOrchestrator).toBe(true);
    expect(shown(model())).toEqual(working);

    // It reaches the person: it waits on them.
    applyStoredEvents(daemon.state, [
      runWaiting({ gate: "escalation", waiting_on: "person", asked_by: "orchestrator" }),
      stageSub({ status: "waiting", waitingOn: "person" }),
    ], false, []);
    expect(daemon.state.workflowRuns[WF]?.heldForOrchestrator).toBeUndefined();
    expect(shown(model())).toEqual(waitingOnYou);
  });

  /** The project's own status line (`syncProjectWorkflowStatus`). */
  const projectStatus = () => daemon.state.projects.find((p) => p.id === "default")?.status;
  /** What tammad's stage-failure park (`pause_for_retry`) sends: no bookmark, a reason code. */
  const STAGE_FAILURES_PARK = {
    gate: "cloud_backoff", reason: "stage_failures", retry_after_ms: 1_766_500_000_000,
    message: "The step failed three times, so Tamma paused it. It tries again by itself in 10 minutes.",
  };

  it("a stage-failure park waits on the machine: in progress, no reason code, the project running", () => {
    replay([
      RUN_STARTED_1175,
      STAGE_STARTED_IMPLEMENT_8116,
      runWaiting({ ...STAGE_FAILURES_PARK, waiting_on: "machine" }),
      stageSub({ status: "running", waitingOn: "machine" }),
    ]);
    expect(daemon.state.workflowRuns[WF]?.status).toBe("waiting");
    expect(shown(model())).toEqual(working);
    expect(projectStatus()).toBe("running");
    expect(JSON.stringify(model())).not.toContain("stage_failures");

    // Not filed under a tracker task, the run is its own story, with no reason either.
    replay([RUN_STARTED_1175, STAGE_STARTED_IMPLEMENT_8116, runWaiting({ ...STAGE_FAILURES_PARK, waiting_on: "machine" })], false);
    const run = findNode(model().tree, `run:${WF}`) as (Node & { reason?: string }) | undefined;
    expect(run?.status).toBe("in_progress");
    expect(run?.reason).toBeUndefined();
    expect(projectStatus()).toBe("running");
  });

  it("a timed cloud retry (bookmarked cloud_backoff) waits on the machine too", () => {
    replay([
      RUN_STARTED_1175,
      STAGE_STARTED_IMPLEMENT_8116,
      runWaiting({ gate: "cloud_backoff", bookmark_id: "bm-cloud-backoff", retry_after_ms: 1_766_500_000_000, waiting_on: "machine" }),
      stageSub({ status: "running", waitingOn: "machine" }),
    ]);
    expect(shown(model())).toEqual(working);
    expect(projectStatus()).toBe("running");
  });

  it("an older daemon's park (no waiting_on, stage waiting) still waits on you", () => {
    replay([RUN_STARTED_1175, STAGE_STARTED_IMPLEMENT_8116, runWaiting(STAGE_FAILURES_PARK), stageSub({ status: "waiting" })]);
    const m = shown(model());
    expect({ stage: m.stage, station: m.station, story: m.story, epic: m.epic }).toEqual({
      stage: "waiting_on_person", station: "waiting_on_person", story: "waiting_on_person", epic: "waiting_on_person",
    });
    expect(projectStatus()).toBe("waiting_decision");
  });

  it("an older daemon's timed cloud retry (bookmarked, no waiting_on) reads the same everywhere", () => {
    replay([
      RUN_STARTED_1175,
      STAGE_STARTED_IMPLEMENT_8116,
      runWaiting({ gate: "cloud_backoff", bookmark_id: "bm-cloud-backoff", retry_after_ms: 1_766_500_000_000 }),
      stageSub({ status: "running" }),
    ]);
    expect(shown(model())).toEqual(working);
    expect(projectStatus()).toBe("running");
  });

  // tammad says `running` on the stage's sub-thread for every flow wait (`sub_thread_wait_status`).
  it.each([
    ["flow_turned_off", "running"],
    ["flow_store_unreadable", "running"],
    ["flow_switch_unreadable", "running"],
    // Only a restart of Tamma ends these two, and an unknown one may be like them.
    ["flow_store_address_unusable", "waiting_decision"],
    ["flow_store_client_unusable", "waiting_decision"],
    ["flow_something_new", "waiting_decision"],
  ])("a flow wait for %s reads the same in the project, the sidebar and the Overview: %s", (reason, project) => {
    const yours = project === "waiting_decision";
    const wait = () => runWaiting({ gate: "flow_off", run: "coding", bookmark_id: "adl.coding", reason, message: "Why it waits." });
    // The sub-thread's status comes after the wait, or (a replay that starts there) before it.
    const sub = () => stageSub({ status: "running" });
    for (const events of [[wait(), sub()], [sub(), wait()], [wait()]]) {
      replay([RUN_STARTED_1175, STAGE_STARTED_IMPLEMENT_8116, ...events]);
      const m = shown(model());
      expect({ ...m, reason: undefined }).toEqual({ ...(yours ? waitingOnYou : working), reason: undefined });
      expect(m.reason).toBeTruthy();
      expect(m.reason).not.toContain(reason);
      expect(projectStatus()).toBe(project);
      expect(daemon.state.subThreads.find((t) => t.id === `${WF}:implement`)?.status).toBe(yours ? "waiting" : "running");
      render(ProjectRow, { props: { project: daemon.state.projects.find((p) => p.id === "default")! } });
      const row = screen.getByTestId("project-row-default");
      expect(row.innerHTML).toContain(yours ? "Waiting on decision" : "Running");
      cleanup();
    }
    // It goes on: nothing of the wait is left.
    applyStoredEvents(daemon.state, [
      ev("WORKFLOW.RUN.RESUMED", { workflow_id: WF, project_id: "default", status: "running", stage_id: "implement", resumed_by: "flow_on" }),
      stageSub({ status: "running" }),
    ], false, []);
    expect(shown(model())).toEqual(working);
    expect(projectStatus()).toBe("running");
  });

  it("a real wait on the person still shows waiting on you (seqs 6636, 6637)", () => {
    replay([RUN_STARTED_1175, RUN_WAITING_PERSON_6636, SUBTHREAD_WAITING_6637]);
    expect(shown(model(), "brief")).toEqual(waitingOnYou);
    expect(model().tree!.status).toBe("waiting_on_person");
  });
});

describe("Overview: a finished status check never starts the next (benchmark s1, 1,322 checks in 36 minutes)", () => {
  it("replaying one whole recorded status check (seqs 349-376), with nothing else changing, asks no more", async () => {
    vi.useFakeTimers();
    try {
      daemon.state = initialDaemonState();
      daemon.state.projects = [
        { id: "default", name: "default", scratch: false, branch: null, pr: null, status: "idle", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false },
      ];
      daemon.state.activeProjectId = "default";
      const call = answerStatus(statusAnswer("default", []));
      render(RightPane);
      await vi.advanceTimersByTimeAsync(0);
      expect(call).toHaveBeenCalledTimes(1);

      // The check this ask started lands in the event store: its run, its 5 sub-threads, every event.
      applyStoredEvents(daemon.state, STATUS_CHECK_349_376, false, []);
      expect(daemon.state.subThreads.filter((s) => s.workflowId === "wf-01a2a30e-e2e8-7265-b3c6-fe9a39a54df4")).toHaveLength(5);
      await vi.advanceTimersByTimeAsync(STATUS_RECHECK_DELAY_MS * 20);
      expect(call).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });
});
