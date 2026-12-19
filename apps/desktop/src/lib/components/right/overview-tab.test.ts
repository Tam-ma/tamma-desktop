import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { lawhAccess } from "../../lawh/access.svelte";
import { buildOverviewModel, classifyDocType, rollupStatuses } from "../../overview/model";
import { applyWorkflowRoute } from "../../shell/actions";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { isRightTabEnabled, LAYOUT_STORAGE_KEY, resolveRightTab, ui } from "../../stores/ui.svelte";
import PreferencesView from "../prefs/PreferencesView.svelte";
import RightPane from "./RightPane.svelte";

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

    render(RightPane);

    // 1. Live status + stale flags + source links.
    expect(screen.getByTestId("overview-stale-flags")).toHaveTextContent("Stale: Approve Flow Catalog Spec");
    expect(screen.getByTestId("overview-status-waiting")).toHaveTextContent("Confirm deployment window");
    expect(screen.getByTestId("overview-status-waiting")).toHaveTextContent("on You");
    expect(screen.getByTestId("overview-status-done")).toHaveTextContent("Approve Flow Catalog Spec: Approve");
    expect(screen.getAllByTestId("overview-source-link").length).toBeGreaterThan(0);

    // 2. Grouped tasks by user and agent roles.
    const groups = screen.getAllByTestId("overview-user-group");
    const actors = groups.map((g) => g.getAttribute("data-actor"));
    expect(actors).toContain("You");
    expect(actors).toContain("developer");
    expect(actors).toContain("tester");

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
    // A cancelled run waits on nobody.
    expect(model.status.waiting.some((w) => w.id === "wait-run-wf-x")).toBe(false);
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

  it("uses the live sub-thread overlay, so a thread waiting on your approval shows as waiting", () => {
    project();
    const sub = { id: "s1", workflowId: "", projectId: "p1", agent: "developer", title: "Edit files", status: "running" as const, lines: [] };
    daemon.state.subThreads = [sub];
    const model = buildOverviewModel({
      state: daemon.state, approvals: [], lawhEnabled: false,
      subThreads: [{ ...sub, status: "waiting" }],
    });
    const dev = model.byUser.find((g) => g.actor === "developer")!;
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

  it("approvals open Waiting on you, and a source with nowhere to go renders as plain text", async () => {
    project();
    daemon.state.tasks = [
      { id: "T-NEXT", title: "Upcoming work", status: "todo", priority: "medium", milestoneId: null, projectId: "p1", source: "linear", url: "", assignee: null, labels: [] },
    ];
    daemon.approvals = [
      { turnId: "turn-1", requestId: "req-1", toolName: "write_file", summary: "Write config", projectId: "p1" },
    ] as unknown as typeof daemon.approvals;
    const model = buildOverviewModel({ state: daemon.state, approvals: daemon.approvals, lawhEnabled: false });
    expect(model.status.waiting.find((w) => w.id === "wait-appr-turn-1-req-1")!.source.kind).toBe("inbox");
    expect(model.byUser.find((g) => g.kind === "person")!.tasks[0]!.target.kind).toBe("inbox");

    render(RightPane);
    const link = screen.getAllByTestId("overview-source-link").find((el) => el.textContent?.trim() === "Approval")!;
    await fireEvent.click(link);
    expect(ui.view).toBe("inbox");
    // The tracker task has no URL and no run: its label is plain text, not a dead button.
    expect(screen.getAllByTestId("overview-source-label").some((el) => el.textContent?.trim() === "T-NEXT")).toBe(true);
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

  it("two failed runs of one issue updated at the same moment: exactly one stands for the issue", () => {
    project();
    const at = Date.now();
    const failed = (id: string) => ({
      workflowId: id, projectId: "p1", definitionId: "adl.feature", issueId: "S-3", source: "local",
      status: "failed", currentStageId: "implement", failure: { message: `failed in ${id}` },
      stages: { implement: { stageId: "implement", title: "Implement", status: "failed" } },
      updatedAt: at,
    });
    daemon.state.workflowRuns = { "wf-a": failed("wf-a"), "wf-b": failed("wf-b") } as unknown as typeof daemon.state.workflowRuns;
    const model = buildOverviewModel({ state: daemon.state, approvals: [], lawhEnabled: false });
    const runWaits = model.status.waiting.filter((w) => w.id.startsWith("wait-run-"));
    expect(runWaits.map((w) => w.id)).toEqual(["wait-run-wf-b"]);
  });
});
