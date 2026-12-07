import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { LawhDecision, StoredEvent } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { formatProviderAccountLabel } from "../../usage/model";
import Composer from "../canvas/Composer.svelte";
import OrcRow from "../canvas/OrcRow.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";
import RightPane from "../right/RightPane.svelte";

let seqNo = 0;
function ev(type: string, payload: Record<string, unknown>): StoredEvent {
  seqNo += 1;
  return {
    seq: String(seqNo),
    event_id: `ev-${seqNo}`,
    type,
    schema_version: 1,
    recorded_at: "2026-11-30T12:00:00Z",
    correlation_id: `corr-${seqNo}`,
    payload,
    tags: [],
  };
}

function resetStore(): void {
  seqNo = 0;
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.chatProvider = null;
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  i18n.setExperimental([]);
  i18n.setLocale("en");
}

beforeEach(() => {
  localStorage.clear();
  resetStore();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  resetStore();
});

describe("v0.1.7 copy polish", () => {
  it("formats Composer provider label without repeating the provider prefix", () => {
    expect(formatProviderAccountLabel("claude", "Claude Code")).toBe("Claude Code");
    expect(formatProviderAccountLabel("codex", "Codex")).toBe("Codex");
    expect(formatProviderAccountLabel("claude", "Work")).toBe("Claude Work");
    expect(formatProviderAccountLabel("—", "—")).toBe("");

    daemon.state.quota = {
      provider: "claude",
      account: "Claude Code",
      sessionPct: 12,
      weeklyPct: 5,
      level: "ok",
    };
    render(Composer);
    expect(screen.getByTestId("composer-provider")).toHaveTextContent("Claude Code");
    expect(screen.getByTestId("composer-provider").textContent).not.toContain("claude Claude");
  });

  it("shows the chosen Tamma AI playbook on the start card and project dock", () => {
    const state = initialDaemonState();
    applyStoredEvents(state, [
      ev("ORC.TOOL.APPROVAL_REQUIRED", { projectId: "shop", proposalId: "p1", flowTitle: "issue-to-pr" }),
      ev("SUBTHREAD.SPAWN.RECORDED", { projectId: "shop", subThreadId: "wf1:issue-to-pr", workflowId: "wf1", agent: "Tamma AI", title: "issue-to-pr", status: "running" }),
    ], false, []);
    const label = "Plan: Tamma AI · Issue to pull request";
    expect(state.threads["shop"]?.[0]).toMatchObject({proposalId: "p1", details: [label]});
    expect(state.subThreads.find(t => t.workflowId === "wf1")).toMatchObject({projectId: "shop", title: label, status: "running"});
  });

  it("supersedes earlier pending start proposals when a newer proposal arrives in the same project", () => {
    const state = initialDaemonState();
    applyStoredEvents(state, [
      ev("ORC.TOOL.APPROVAL_REQUIRED", { projectId: "shop", proposalId: "p1", flowKind: "adl.plan" }),
      ev("ORC.TOOL.APPROVAL_REQUIRED", { projectId: "shop", proposalId: "p2", flowKind: "adl.issue-to-pr" }),
    ], false, []);
    const thread = state.threads["shop"] ?? [];
    expect(thread).toHaveLength(2);
    expect(thread[0]).toMatchObject({ id: "p1", proposalId: null, label: "Superseded by a newer proposal" });
    expect(thread[1]).toMatchObject({ id: "p2", proposalId: "p2", label: "Ready to start" });
  });

  it("fetches start card details via local IPC, ignores any event proposal payload, and maps legacy stage/review titles", async () => {
    const state = daemon.state;
    applyStoredEvents(
      state,
      [
        ev("PROJECT.REGISTRATION.RECORDED", { projectId: "shop", name: "shop-utils", registered: true }),
        ev("ORC.TOOL.APPROVAL_REQUIRED", {
          projectId: "shop",
          proposalId: "prop-1",
          flowKind: "adl.issue-to-pr",
          // Even if a legacy/unexpected event carries a proposal object, projection must ignore it.
          proposal: {
            title: "Should not read from event",
            repo_path: "/home/dev/leaked-from-event",
            test_command: ["echo", "leaked"],
          },
        }),
        ev("SUBTHREAD.SPAWN.RECORDED", {
          subThreadId: "wf-1:ambiguity",
          projectId: "shop",
          agent: "analyst",
          title: "Assess ambiguity",
          status: "running",
          workflowId: "wf-1",
        }),
        ev("LAWH.DECISION.PUBLISHED", {
          decisionId: "task-6ad0cf4f1234",
          projectId: "shop",
          title: "Accept the review",
          summary: "Review the review and decide whether work should continue.",
          source: "task",
          taskKind: "acceptance",
          revision: 1,
          workflowId: "wf-1",
          options: [
            { id: "accept", label: "Accept", votes: 0, recommended: true },
            { id: "request_revision", label: "Request revision", votes: 0 },
            { id: "reject", label: "Reject", votes: 0 },
          ],
        }),
      ],
      true,
      [],
    );

    const startRow = state.threads["shop"]?.find((i) => i.kind === "activity");
    expect(startRow?.kind).toBe("activity");
    if (startRow?.kind === "activity") {
      expect(startRow.label).toBe("Ready to start");
      expect(startRow.details).toEqual(["Fix and merge"]);
      expect(startRow.details.join(" ")).not.toContain("leaked");
    }
    expect(state.projects.find((p) => p.id === "shop")?.repoPath).toBeUndefined();
    expect(state.subThreads[0]?.title).toBe("Clarity check");
    expect(state.decisions[0]?.summary).toBe("Check the reviewer's verdict and decide whether work should continue.");

    let resolveProposal!: (value: unknown) => void;
    const spy = vi.spyOn(daemon, "call").mockImplementation(
      () => new Promise((resolve) => { resolveProposal = resolve; }),
    );
    if (startRow) render(OrcRow, { props: { item: startRow } });

    // Approval must stay disabled while proposal details are still loading.
    expect(screen.getByTestId("orc-row-action")).toBeDisabled();
    expect(screen.getByTestId("orc-proposal-loading")).toBeInTheDocument();

    resolveProposal({
      proposal_id: "prop-1",
      project_id: "shop",
      state: "recorded",
      flow_kind: "adl.issue-to-pr",
      flow_title: "Fix and merge",
      title: "Fix pageCount",
      brief: "Round up partial pages",
      repo_path: "/home/dev/shop-utils",
      test_command: ["npm", "run", "test"],
      lint_command: ["npm", "run", "lint"],
    });

    await waitFor(() => {
      const text = screen.getByTestId("orc-proposal-details").textContent ?? "";
      expect(text).toContain("Fix and merge");
      expect(text).toContain("Fix pageCount");
      expect(text).toContain("Round up partial pages");
      expect(text).not.toContain('["npm"');
      expect(text).not.toContain("/home/dev/shop-utils");
      // The commands are fields the person can edit before approving.
      expect(screen.getByTestId("orc-start-test-input")).toHaveValue("npm run test");
      expect(screen.getByTestId("orc-start-lint-input")).toHaveValue("npm run lint");
    });
    expect(screen.getByTestId("orc-row-action")).toBeEnabled();
    expect(spy).toHaveBeenCalledWith({
      op: "orc_start_proposal",
      project_id: "shop",
      proposal_id: "prop-1",
    });
    expect(state.projects.find((p) => p.id === "shop")?.repoPath).toBe("/home/dev/shop-utils");
  });

  it("keeps Approve disabled on proposal load failure or non-recorded state and supports retry", async () => {
    const item = {
      kind: "activity" as const,
      id: "prop-2",
      at: Date.now(),
      label: "Ready to start",
      projectId: "shop",
      proposalId: "prop-2",
      details: ["Fix and merge"],
      runId: null,
    };
    const spy = vi
      .spyOn(daemon, "call")
      .mockRejectedValueOnce(new Error("daemon temporarily unavailable"))
      .mockResolvedValueOnce({
        proposal_id: "prop-2",
        project_id: "shop",
        state: "recorded",
        flow_kind: "adl.issue-to-pr",
        flow_title: "Fix and merge",
        test_command: ["cargo", "test"],
        lint_command: ["cargo", "clippy"],
      });

    render(OrcRow, { props: { item } });

    await waitFor(() => {
      expect(screen.getByTestId("orc-proposal-error")).toBeInTheDocument();
    });
    expect(screen.getByTestId("orc-row-action")).toBeDisabled();

    // Retry loads the details and enables approval once state is "recorded".
    await userEvent.click(screen.getByTestId("orc-proposal-retry"));
    await waitFor(() => {
      expect(screen.getByTestId("orc-start-test-input")).toHaveValue("cargo test");
      expect(screen.getByTestId("orc-start-lint-input")).toHaveValue("cargo clippy");
      expect(screen.getByTestId("orc-row-action")).toBeEnabled();
    });
    expect(screen.queryByTestId("orc-proposal-error")).not.toBeInTheDocument();
    expect(spy).toHaveBeenCalledTimes(2);

    // An already-approved (non-recorded) proposal never enables the Approve button.
    cleanup();
    vi.spyOn(daemon, "call").mockResolvedValueOnce({
      proposal_id: "prop-2",
      project_id: "shop",
      state: "approved",
      flow_kind: "adl.issue-to-pr",
      flow_title: "Fix and merge",
      test_command: ["cargo", "test"],
    });
    render(OrcRow, { props: { item } });
    await waitFor(() => {
      expect(screen.getByTestId("orc-start-checks-shown").textContent).toContain("Test: cargo test");
    });
    expect(screen.queryByTestId("orc-start-test-input")).toBeNull();
    expect(screen.getByTestId("orc-row-action")).toBeDisabled();
  });

  it("shows project + plain subject on DecisionCard and hides raw task/worktree ids in Details", async () => {
    daemon.state.projects = [
      {
        id: "shop",
        name: "shop-utils",
        scratch: false,
        branch: "main",
        pr: null,
        status: "running",
        currentTask: "",
        activeSubThreads: 0,
        pendingDecisions: 1,
        completed: false,
      },
    ];
    const reviewDecision: LawhDecision = {
      id: "task-6ad0cf4f9999",
      projectId: "shop",
      title: "Accept the review",
      summary: "Review the review and decide whether work should continue.",
      url: "",
      status: "pending",
      at: Date.now(),
      severity: "normal",
      source: "task",
      taskKind: "acceptance",
      taskRevision: 1,
      workflowId: "wf-019abc",
      documentId: "doc-review-1",
      documentType: "review",
      documentBody: {
        summary: "All pagination tests pass. ".repeat(30),
        verdict: "approve",
        subject: { kind: "diff", id: "wt-01a22e01-deadbeef", revision: "abcdef1234567890" },
      },
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0 },
        { id: "reject", label: "Reject", votes: 0 },
      ],
      myVote: null,
      lockedOption: null,
    };

    vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.textContent?.startsWith("All pagination tests pass.") ? 100 : 0;
    });
    render(DecisionCard, { props: { decision: reviewDecision } });

    expect(screen.getByTestId("decision-header-meta")).toHaveTextContent("Change in shop-utils");
    expect(screen.getByTestId("decision-header-meta").textContent).not.toContain("task-6ad0cf4f");
    expect(screen.getByTestId("decision-document")).toHaveTextContent("Change in shop-utils");
    expect(screen.getByTestId("decision-document").textContent).not.toContain("wt-01a22e01");
    expect(screen.getByText("Check the reviewer's verdict and decide whether work should continue.")).toBeInTheDocument();

    expect(screen.getByTestId("decision-verdict")).toHaveTextContent("approve");
    expect(screen.getByTestId("decision-document")).not.toHaveTextContent("Verdict");
    expect(screen.getByTestId("decision-actions").closest("footer")).toHaveClass("sticky", "bottom-0");
    const toggle = screen.getByRole("button", { name: "Show more" });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    toggle.focus();
    await userEvent.keyboard("{Enter}");
    expect(screen.getByRole("button", { name: "Show less" })).toHaveAttribute("aria-expanded", "true");
    await userEvent.keyboard(" ");
    expect(toggle).toHaveAttribute("aria-expanded", "false");

    const details = screen.getByTestId("decision-details") as HTMLDetailsElement;
    expect(details.open).toBe(false);
    expect(details.textContent).toContain("task-6ad0cf4f9999");
    expect(details.textContent).toContain("wt-01a22e01-deadbeef");
  });
});

describe("one-click single-choice decisions", () => {
  function taskDecision(overrides: Partial<LawhDecision> = {}): LawhDecision {
    return {
      id: "task-plan-1",
      projectId: "shop",
      title: "Accept the plan",
      summary: "Review the plan and decide whether work should continue.",
      url: "",
      status: "pending",
      at: Date.now(),
      severity: "normal",
      source: "task",
      taskKind: "acceptance",
      taskRevision: 1,
      options: [
        { id: "accept", label: "Accept", votes: 0, recommended: true },
        { id: "request_revision", label: "Request revision", votes: 0 },
        { id: "reject", label: "Reject", votes: 0 },
      ],
      myVote: null,
      lockedOption: null,
      ...overrides,
    };
  }

  it("commits Accept in one click with no Lock decision button", async () => {
    daemon.state.activeProjectId = "shop";
    daemon.state.decisions = [taskDecision()];
    ui.setRightTab("lawh");
    const req = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const op = (args as { op?: Record<string, unknown> })?.op;
      if (op?.["op"] === "task_respond") {
        return {
          task: {
            task_id: "task-plan-1",
            kind: "acceptance",
            workflow_id: "wf-1",
            project_id: "shop",
            title: "Accept the plan",
            summary: "Review the plan and decide whether work should continue.",
            state: "resolved",
            revision: 2,
            response: { decision: "accept" },
            created_at: "2026-11-30T12:00:00Z",
          },
        } as never;
      }
      return { decisions: [] } as never;
    });

    render(RightPane);

    expect(screen.queryByRole("button", { name: /Lock decision/ })).toBeNull();
    await userEvent.click(screen.getByTestId("decision-option-accept"));

    await waitFor(() => expect(screen.getByText("Locked")).toBeInTheDocument());
    expect(req).toHaveBeenCalledWith("daemon_call", {
      op: {
        op: "task_respond",
        task_id: "task-plan-1",
        expected_revision: 1,
        response: "accept",
      },
    });
  });

  it("requires inline confirmation before committing destructive Reject", async () => {
    daemon.state.activeProjectId = "shop";
    daemon.state.decisions = [taskDecision()];
    ui.setRightTab("lawh");
    const taskOps: Record<string, unknown>[] = [];
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const op = (args as { op?: Record<string, unknown> })?.op;
      if (op?.["op"] === "task_respond") {
        taskOps.push(op);
        return {
          task: {
            task_id: "task-plan-1",
            kind: "acceptance",
            workflow_id: "wf-1",
            project_id: "shop",
            title: "Accept the plan",
            summary: "Review the plan and decide whether work should continue.",
            state: "resolved",
            revision: 2,
            response: { decision: "reject" },
            created_at: "2026-11-30T12:00:00Z",
          },
        } as never;
      }
      return { decisions: [] } as never;
    });

    render(RightPane);

    await userEvent.click(screen.getByTestId("decision-option-reject"));
    expect(taskOps).toHaveLength(0);
    expect(screen.getByTestId("decision-confirm")).toHaveTextContent("Confirm Reject?");

    // Cancel dismisses without calling daemon.
    await userEvent.click(screen.getByTestId("decision-confirm-cancel"));
    expect(screen.queryByTestId("decision-confirm")).toBeNull();
    expect(taskOps).toHaveLength(0);

    // Re-click and confirm commits reject.
    await userEvent.click(screen.getByTestId("decision-option-reject"));
    await userEvent.click(screen.getByTestId("decision-confirm-submit"));
    await waitFor(() => expect(screen.getByText("Locked")).toBeInTheDocument());
    expect(taskOps).toEqual([
      {
        op: "task_respond",
        task_id: "task-plan-1",
        expected_revision: 1,
        response: "reject",
      },
    ]);
  });

  it("requires feedback and confirmation for Request revision", async () => {
    daemon.state.activeProjectId = "shop";
    daemon.state.decisions = [taskDecision()];
    ui.setRightTab("lawh");
    const taskOps: Record<string, unknown>[] = [];
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const op = (args as { op?: Record<string, unknown> })?.op;
      if (op?.["op"] === "task_respond") {
        taskOps.push(op);
        return {
          task: {
            task_id: "task-plan-1",
            kind: "acceptance",
            workflow_id: "wf-1",
            project_id: "shop",
            title: "Accept the plan",
            summary: "Review the plan and decide whether work should continue.",
            state: "resolved",
            revision: 2,
            response: { decision: "request_revision" },
            created_at: "2026-11-30T12:00:00Z",
          },
        } as never;
      }
      return { decisions: [] } as never;
    });

    render(RightPane);

    await userEvent.click(screen.getByTestId("decision-option-request_revision"));
    expect(taskOps).toHaveLength(0);
    expect(screen.getByTestId("decision-confirm-submit")).toBeDisabled();

    await userEvent.type(screen.getByTestId("decision-feedback"), "Cover negative perPage values");
    expect(screen.getByTestId("decision-confirm-submit")).toBeEnabled();

    await userEvent.click(screen.getByTestId("decision-confirm-submit"));
    await waitFor(() => expect(screen.getByText("Locked")).toBeInTheDocument());
    expect(taskOps).toEqual([
      {
        op: "task_respond",
        task_id: "task-plan-1",
        expected_revision: 1,
        response: "request_revision",
        feedback: "Cover negative perPage values",
      },
    ]);
  });

  it("keeps explicit acknowledgement for always_escalate single-choice decisions and preserves multi-voter quorum flow", async () => {
    daemon.state.decisions = [taskDecision({ id: "task-force-1", severity: "always_escalate" })];
    ui.setRightTab("lawh");
    vi.spyOn(daemon, "request").mockResolvedValue({ decisions: [] } as never);

    render(RightPane);
    expect(screen.getByTestId("decision-option-accept")).toBeDisabled();
    await userEvent.click(screen.getByRole("checkbox"));
    expect(screen.getByTestId("decision-option-accept")).toBeEnabled();
    cleanup();

    const multi: LawhDecision = {
      id: "lawh-multi",
      projectId: "shop",
      title: "Choose release branch",
      summary: "Needs two maintainers.",
      url: "",
      status: "pending",
      at: Date.now(),
      severity: "normal",
      quorum: 2,
      revision: 1,
      answerSeq: 0,
      lawhStatus: "open",
      options: [
        { id: "a", label: "Release now", votes: 0, recommended: true },
        { id: "b", label: "Wait for Monday", votes: 0 },
      ],
      myVote: null,
      lockedOption: null,
    };
    render(DecisionCard, { props: { decision: multi } });
    expect(screen.getByTestId("agreement")).toBeInTheDocument();
    expect(screen.getByTestId("decision-submit")).toBeDisabled();
    await userEvent.click(screen.getByRole("radio", { name: /Release now/ }));
    expect(screen.getByTestId("decision-submit")).toBeEnabled();
  });
});
