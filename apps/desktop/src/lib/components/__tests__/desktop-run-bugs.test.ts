import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { applyEvent, initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { usage } from "../../stores/usage.svelte";
import { formatElapsed } from "../../usage/limits";
import { normalizeTurnPage } from "../../usage/provider-setup";
import ApprovalCard from "../canvas/ApprovalCard.svelte";
import Composer from "../canvas/Composer.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";
import RightPane from "../right/RightPane.svelte";
import UsageTab from "../usage/UsageTab.svelte";
import TasksBoard from "../views/TasksBoard.svelte";
import UsageLimits from "../views/UsageLimits.svelte";

function resetStore(): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.chatProvider = null;
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  i18n.setExperimental([]);
  i18n.setLocale("en");
}

describe("Desktop run bug regressions", () => {
  beforeEach(() => {
    localStorage.clear();
    resetStore();
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    resetStore();
  });

  it("#2 routes workflow task decisions through task_respond, renders plan text, and clears stale errors on lock", async () => {
    applyEvent(
      daemon.state,
      {
        kind: "tammad.events",
        reset: true,
        highWater: "1",
        events: [
          {
            seq: "1",
            event_id: "ev-plan-gate",
            type: "LAWH.DECISION.PUBLISHED",
            schema_version: 1,
            recorded_at: "2026-11-30T10:00:00Z",
            correlation_id: "c-1",
            payload: {
              decisionId: "task-abc123",
              projectId: "demo",
              title: "Accept Plan r1",
              summary: "Plan for issue shop-1 needs a local decision.",
              url: "",
              severity: "normal",
              source: "task",
              taskKind: "acceptance",
              revision: 1,
              workflowId: "wf-1",
              subject: { kind: "document", id: "doc-plan-1", revision: "1" },
              document: {
                id: "doc-plan-1",
                type: "plan",
                revision: 1,
                body: {
                  summary: "Fix pageCount off-by-one rounding in shop-utils.",
                  tasks: [
                    {
                      id: "P1",
                      title: "Use Math.ceil in pageCount",
                      files: ["src/pagination.js"],
                      testIntent: "pageCount(25, 10) returns 3.",
                      dependsOn: [],
                    },
                  ],
                },
              },
              options: [
                { id: "accept", label: "Accept", votes: 0, recommended: true },
                { id: "request_revision", label: "Request revision", votes: 0, recommended: false },
                { id: "reject", label: "Reject", votes: 0, recommended: false },
              ],
            },
            tags: [],
          },
        ],
      },
      [],
    );

    let taskRespondCalls = 0;
    const taskRespondOps: Record<string, unknown>[] = [];
    const requestSpy = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const op = (args as { op?: Record<string, unknown> })?.op;
      if (op?.["op"] === "task_respond") {
        taskRespondOps.push(op);
        taskRespondCalls += 1;
        if (taskRespondCalls === 1) throw new Error("transient network glitch");
        return {
          task: {
            task_id: "task-abc123",
            kind: "acceptance",
            workflow_id: "wf-1",
            project_id: "demo",
            title: "Accept Plan r1",
            summary: "Plan for issue shop-1 needs a local decision.",
            state: "resolved",
            revision: 2,
            response: { decision: "accept" },
            created_at: "2026-11-30T10:00:00Z",
          },
          resumed: true,
        } as never;
      }
      if (op?.["op"] === "lawh_decision_answer") {
        throw new Error(`unexpected Lawh op for workflow task: ${String(op["op"])}`);
      }
      return { decisions: [] } as never;
    });

    ui.setRightTab("lawh");
    render(RightPane);

    // Plan text is rendered directly; never "This decision has no rendered page."
    expect(screen.queryByText(/no rendered page/i)).toBeNull();
    expect(screen.getByTestId("decision-document")).toHaveTextContent("Fix pageCount off-by-one rounding in shop-utils.");
    expect(screen.getByTestId("decision-document")).toHaveTextContent("Use Math.ceil in pageCount");
    expect(screen.getByTestId("decision-document")).toHaveTextContent("src/pagination.js");

    // First click hits an error; then locking clears the stale error completely.
    await userEvent.click(screen.getByRole("radio", { name: /Accept/ }));
    await userEvent.click(screen.getByTestId("decision-submit"));
    await waitFor(() => expect(screen.getByTestId("decision-error")).toHaveTextContent("transient network glitch"));

    await userEvent.click(screen.getByTestId("decision-submit"));
    await waitFor(() => expect(screen.getByText("Locked")).toBeInTheDocument());
    expect(screen.queryByTestId("decision-error")).toBeNull();

    // Must route through task_respond, NEVER lawh_decision_answer.
    expect(taskRespondOps).toHaveLength(2);
    expect(taskRespondOps[0]).toMatchObject({
      op: "task_respond",
      task_id: "task-abc123",
      expected_revision: 1,
      response: "accept",
    });
    expect(
      requestSpy.mock.calls.some((c) => {
        const op = (c[1] as { op?: { op?: string } })?.op?.op;
        return op === "lawh_decision_answer";
      }),
    ).toBe(false);
  });

  it("#2 clears a stale error when a task decision is locked externally via event", async () => {
    const decision = {
      id: "task-ext-1",
      projectId: "demo",
      title: "Accept Plan r1",
      summary: "Needs approval",
      url: "",
      status: "pending" as const,
      at: 1000,
      severity: "normal" as const,
      source: "task" as const,
      taskRevision: 1,
      options: [{ id: "accept", label: "Accept", votes: 0, recommended: true }],
      myVote: null,
      lockedOption: null,
    };
    daemon.state.decisions = [decision];
    vi.spyOn(daemon, "request").mockRejectedValueOnce(new Error("boom"));

    render(DecisionCard, { props: { decision: daemon.state.decisions[0]! } });
    await userEvent.click(screen.getByRole("radio", { name: /Accept/ }));
    await userEvent.click(screen.getByTestId("decision-submit"));
    await waitFor(() => expect(screen.getByTestId("decision-error")).toBeInTheDocument());

    // Simulate acceptance arriving from CLI (`LAWH.DECISION.LOCKED`).
    applyEvent(
      daemon.state,
      {
        kind: "tammad.events",
        reset: false,
        highWater: "10",
        events: [
          {
            seq: "10",
            event_id: "ev-lock",
            type: "LAWH.DECISION.LOCKED",
            schema_version: 1,
            recorded_at: "2026-11-30T10:01:00Z",
            correlation_id: "c-2",
            payload: { decisionId: "task-ext-1", optionId: "accept" },
            tags: [],
          },
        ],
      },
      [],
    );
    await waitFor(() => expect(screen.getByText("Locked")).toBeInTheDocument());
    expect(screen.queryByTestId("decision-error")).toBeNull();
  });

  it("#3 formats elapsed time cleanly (never 'Checked now ago') and removes developer copy from UsageTab", () => {
    expect(formatElapsed(0)).toBeNull();
    expect(formatElapsed(-500)).toBeNull();
    expect(formatElapsed(45_000)).toBeNull();
    expect(formatElapsed(120_000)).toBe("2m");
    expect(formatElapsed(3_900_000)).toBe("1h 5m");

    usage.checkedAt = Date.now();
    usage.loading = false;
    vi.spyOn(usage, "refresh").mockResolvedValue();
    render(UsageLimits);
    expect(screen.getByTestId("checked-at")).toHaveTextContent("Checked just now");
    expect(screen.getByTestId("checked-at").textContent).not.toMatch(/now ago/i);
    cleanup();

    render(UsageTab, { props: { now: Date.now() } });
    const empty = screen.getByTestId("usage-empty").textContent ?? "";
    expect(empty).not.toContain("PROVIDER_RUN.FINISH");
    expect(document.body.textContent ?? "").not.toContain("provider.budget.status");
  });

  it("#4 carries and displays the full approval command, supports copy, and truncates only when collapsed", async () => {
    const longCommand =
      'cd /Users/example/project && git status --short && grep -rn "pageCount" src/ test/ && npm test -- --reporter=verbose --grep "pagination edge cases for exact page boundaries" && ls -la src/utils';
    expect(longCommand.length).toBeGreaterThan(180);

    const page = normalizeTurnPage({
      turn_id: "t-9",
      status: "running",
      next_after_seq: 1,
      events: [],
      pending_approvals: [
        {
          request: {
            request_id: "req-long",
            tool_name: "Bash",
            input: { command: longCommand },
          },
          expires_at_ms: 100_000,
        },
      ],
    });
    const approval = page.approvals[0]!;
    expect(approval.detail).toBe(longCommand);
    expect(approval.summary.length).toBeLessThan(longCommand.length);
    expect(approval.summary.endsWith("…")).toBe(true);

    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });

    render(ApprovalCard, { props: { approval, now: 10_000 } });
    const detailEl = screen.getByTestId("approval-detail");
    expect(detailEl.textContent).toBe(longCommand);
    expect(detailEl.className).toContain("font-mono");
    expect(detailEl.className).toContain("overflow-auto");

    await userEvent.click(screen.getByTestId("approval-copy"));
    expect(writeText).toHaveBeenCalledWith(longCommand);

    await userEvent.click(screen.getByTestId("approval-toggle"));
    expect(screen.queryByTestId("approval-detail")).toBeNull();
    expect(screen.getByTestId("approval-summary")).toHaveTextContent(approval.summary);
  });

  it("#6 shows an honest empty state on TasksBoard instead of '0 issues · synced from Linear'", () => {
    daemon.state.tasks = [];
    render(TasksBoard);
    expect(screen.getByTestId("tasks-summary").textContent).not.toMatch(/Linear/i);
    expect(screen.getByTestId("tasks-empty")).toHaveTextContent("No issues connected yet");
    expect(screen.getByTestId("tasks-connect")).toBeInTheDocument();
    cleanup();

    daemon.state.tasks = [
      {
        id: "GH-1",
        title: "Fix pagination",
        status: "todo",
        priority: "high",
        milestoneId: null,
        projectId: "demo",
        source: "github",
        url: "https://github.com/org/repo/issues/1",
        assignee: null,
        labels: [],
      },
    ];
    render(TasksBoard);
    expect(screen.getByTestId("tasks-summary")).toHaveTextContent("1 issue · synced from GitHub");
  });

  it("#8 Composer never shows '— —': shows routed provider or 'Choose a provider'", async () => {
    daemon.state.quota = { provider: "—", account: "—", sessionPct: null, weeklyPct: null, level: "unknown" };
    daemon.chatProvider = null;
    render(Composer);
    expect(screen.getByTestId("composer-provider")).toHaveTextContent("Choose a provider");
    expect(screen.getByTestId("composer-provider").textContent).not.toContain("—");

    daemon.chatProvider = "Claude work";
    await waitFor(() => expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude work"));
  });
});
