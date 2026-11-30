import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { LawhDecision, StoredEvent } from "../../ipc/types";
import { extractDocumentView, readableOutput } from "../../lawh/document-view";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import OrcRow from "../canvas/OrcRow.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";
import DocumentPreview from "../lawh/DocumentPreview.svelte";
import ReviewThread from "../review/ReviewThread.svelte";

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

describe("1. Reviewer labels in ReviewThread", () => {
  it("shows the tool name once when provider and account match (case-insensitive, trimmed)", async () => {
    vi.spyOn(daemon, "call").mockResolvedValue({
      review_history: [
        {
          kind: "plan",
          document_id: "review-1",
          subject_id: "plan-1",
          verdict: "approve",
          summary: "Looks good.",
          issues: [],
          reviewers: [
            { provider: "codex", account: "Codex", verdict: "approve", summary: "Looks good.", issues: [] },
            { provider: "Claude", account: "  claude  ", verdict: "approve", summary: "Confirmed.", issues: [] },
          ],
          responses: null,
          changes: [],
        },
      ],
    });

    render(ReviewThread, { props: { workflowId: "wf-1", kind: "plan", expanded: true } });

    const headings = await screen.findAllByRole("heading", { level: 4 });
    expect(headings[0]).toHaveTextContent("Codex · Approve");
    expect(headings[0]?.textContent).not.toContain("Codex · Codex");
    expect(headings[1]).toHaveTextContent("Claude · Approve");
    expect(headings[1]?.textContent).not.toContain("Claude · claude");
  });

  it("formats differing tool and account names as 'Tool (account name)'", async () => {
    vi.spyOn(daemon, "call").mockResolvedValue({
      review_history: [
        {
          kind: "diff",
          document_id: "review-2",
          subject_id: "wt-1",
          verdict: "request_changes",
          summary: "One change needed.",
          issues: [],
          reviewers: [
            { provider: "codex", account: "Team account", verdict: "request_changes", summary: "One change needed.", issues: [] },
          ],
          responses: null,
          changes: [],
        },
      ],
    });

    render(ReviewThread, { props: { workflowId: "wf-2", kind: "diff", expanded: true } });

    const heading = await screen.findByRole("heading", { level: 4 });
    expect(heading).toHaveTextContent("Codex (Team account) · Request changes");
    expect(heading.textContent).not.toContain("Codex · Team account");
  });
});

describe("2. Step titles instead of internal step ids and field names", () => {
  const planBody = {
    summary: "Fix pagination and update task-tests-pagecount.dependsOn to wait for task-fix-pagecount.",
    tasks: [
      {
        id: "task-fix-pagecount",
        title: "Fix pageCount rounding",
        files: ["src/pagination.ts"],
        testIntent: "Use Math.ceil for partial pages.",
        dependsOn: [],
      },
      {
        id: "task-tests-pagecount",
        title: "Add page-count tests",
        files: ["test/pagination.test.ts"],
        testIntent: "Runs after task-fix-pagecount.",
        dependsOn: ["task-fix-pagecount"],
      },
    ],
    addressedComments: [
      {
        issueId: "dep-order",
        response: "Updated task-tests-pagecount.dependsOn to include task-fix-pagecount.",
      },
    ],
  };

  it("maps dependsOn ids to step titles and hides raw task ids and .dependsOn in DocumentPreview", () => {
    const decision: LawhDecision = {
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
      workflowId: "wf-1",
      documentId: "doc-plan-1",
      documentType: "plan",
      documentBody: planBody,
      options: [{ id: "accept", label: "Accept", votes: 0, recommended: true }],
      myVote: null,
      lockedOption: null,
    };

    render(DocumentPreview, { props: { decision, projectName: "shop-utils" } });

    const doc = screen.getByTestId("decision-document");
    const text = doc.textContent ?? "";
    expect(text).toContain("Fix pageCount rounding");
    expect(text).toContain("Add page-count tests");
    expect(text).toMatch(/depends on 'Fix pageCount rounding'/i);
    expect(text).not.toContain("task-fix-pagecount");
    expect(text).not.toContain("task-tests-pagecount");
    expect(text).not.toContain(".dependsOn");
    expect(text).not.toContain("dependsOn");
  });

  it("maps step ids and field names in readableOutput and ReviewThread fallback text", async () => {
    const rendered = readableOutput(JSON.stringify(planBody));
    expect(rendered).toContain("Add page-count tests");
    expect(rendered).toMatch(/depends on 'Fix pageCount rounding'/i);
    expect(rendered).not.toContain("task-tests-pagecount");
    expect(rendered).not.toContain("task-fix-pagecount");
    expect(rendered).not.toContain(".dependsOn");

    const view = extractDocumentView(planBody);
    expect(view?.tasks[1]?.dependsOn).toEqual(["Fix pageCount rounding"]);

    vi.spyOn(daemon, "call").mockResolvedValue({
      step_titles: {
        "task-fix-pagecount": "Fix pageCount rounding",
        "task-tests-pagecount": "Add page-count tests",
      },
      review_history: [
        {
          kind: "plan",
          document_id: "review-1",
          subject_id: "plan-1",
          verdict: "request_changes",
          summary: "Fix task-tests-pagecount.dependsOn before coding.",
          issues: [
            {
              id: "dep-1",
              severity: "major",
              description: "task-tests-pagecount.dependsOn does not include task-fix-pagecount.",
              proposedAction: "Add task-fix-pagecount to task-tests-pagecount.dependsOn.",
            },
          ],
          reviewers: [
            {
              provider: "codex",
              account: "Codex",
              verdict: "request_changes",
              summary: "Fix task-tests-pagecount.dependsOn before coding.",
              issues: [
                {
                  id: "dep-1",
                  severity: "major",
                  description: "task-tests-pagecount.dependsOn does not include task-fix-pagecount.",
                  proposedAction: "Add task-fix-pagecount to task-tests-pagecount.dependsOn.",
                },
              ],
            },
          ],
          responses: [
            {
              issueId: "dep-1",
              response: "Updated task-tests-pagecount.dependsOn to include task-fix-pagecount.",
            },
          ],
          changes: [],
        },
      ],
    });

    render(ReviewThread, { props: { workflowId: "wf-1", kind: "plan", expanded: true } });
    const summary = await screen.findByText(/Review · Plan · Request changes/);
    const text = summary.closest("details")?.textContent ?? "";
    expect(text).toContain("Add page-count tests");
    expect(text).toContain("Fix pageCount rounding");
    expect(text).not.toContain("task-tests-pagecount");
    expect(text).not.toContain("task-fix-pagecount");
    expect(text).not.toContain(".dependsOn");
  });
});

describe("3. Plain card titles in long reviews", () => {
  it("normalizes legacy acceptance titles into plain numbered titles across projection, DecisionCard, and OrcRow", () => {
    const state = initialDaemonState();
    applyStoredEvents(
      state,
      [
        ev("LAWH.DECISION.PUBLISHED", {
          decisionId: "task-plan-1",
          projectId: "shop",
          title: "Accept the plan",
          summary: "Review the plan and decide whether work should continue.",
          source: "task",
          taskKind: "acceptance",
          revision: 1,
          document: { id: "doc-plan-1", type: "plan", revision: 1, body: { summary: "Plan" } },
          options: [{ id: "accept", label: "Accept", votes: 0, recommended: true }],
        }),
        ev("LAWH.DECISION.PUBLISHED", {
          decisionId: "task-plan-2",
          projectId: "shop",
          title: "Accept the plan (revision 2)",
          summary: "Review the plan and decide whether work should continue.",
          source: "task",
          taskKind: "acceptance",
          revision: 1,
          document: { id: "doc-plan-2", type: "plan", revision: 2, body: { summary: "Plan v2" } },
          options: [{ id: "accept", label: "Accept", votes: 0, recommended: true }],
        }),
        ev("LAWH.DECISION.PUBLISHED", {
          decisionId: "task-rev-1",
          projectId: "shop",
          title: "Accept the review",
          summary: "Review the review and decide whether work should continue.",
          source: "task",
          taskKind: "acceptance",
          revision: 1,
          document: { id: "doc-rev-1", type: "review", revision: 1, body: { summary: "Review 1", verdict: "request_changes", subject: { kind: "diff", id: "wt-1", revision: "abc" } } },
          options: [{ id: "accept", label: "Accept", votes: 0, recommended: true }],
        }),
        ev("LAWH.DECISION.PUBLISHED", {
          decisionId: "task-rev-2",
          projectId: "shop",
          title: "Accept the second review",
          summary: "Review the review and decide whether work should continue.",
          source: "task",
          taskKind: "acceptance",
          revision: 1,
          document: { id: "doc-rev-2", type: "review", revision: 1, body: { summary: "Review 2", verdict: "request_changes", subject: { kind: "diff", id: "wt-1", revision: "def" } } },
          options: [{ id: "accept", label: "Accept", votes: 0, recommended: true }],
        }),
        ev("LAWH.DECISION.PUBLISHED", {
          decisionId: "task-rev-3",
          projectId: "shop",
          title: "Accept the second review (revision 2)",
          summary: "Review the review and decide whether work should continue.",
          source: "task",
          taskKind: "acceptance",
          revision: 1,
          document: { id: "doc-rev-3", type: "review", revision: 2, body: { summary: "Review 3", verdict: "approve", subject: { kind: "diff", id: "wt-1", revision: "ghi" } } },
          options: [{ id: "accept", label: "Accept", votes: 0, recommended: true }],
        }),
      ],
      true,
      [],
    );

    expect(state.decisions.map((d) => d.title)).toEqual([
      "Accept the plan",
      "Accept the updated plan (version 2)",
      "Review 1 of the change",
      "Review 2 of the change",
      "Review 3 of the change",
    ]);

    const threadTitles = (state.threads["shop"] ?? []).map((item) => (item.kind === "decision" ? item.title : ""));
    expect(threadTitles).toEqual([
      "Accept the plan",
      "Accept the updated plan (version 2)",
      "Review 1 of the change",
      "Review 2 of the change",
      "Review 3 of the change",
    ]);

    // DecisionCard also normalizes legacy titles even if passed directly without projection.
    render(DecisionCard, {
      props: {
        decision: {
          ...state.decisions[3]!,
          title: "Accept the second review",
        },
      },
    });
    expect(screen.getByRole("heading", { level: 3 })).toHaveTextContent("Review 2 of the change");
    cleanup();

    // OrcRow also renders the plain title.
    render(OrcRow, {
      props: {
        item: {
          kind: "decision",
          id: "dc-task-rev-2",
          decisionId: "task-rev-2",
          title: "Accept the second review (revision 2)",
          severity: "normal",
          at: Date.now(),
        },
      },
    });
    expect(document.body.textContent).toContain("Review 3 of the change");
    expect(document.body.textContent).not.toContain("Accept the second review (revision 2)");
  });
});
