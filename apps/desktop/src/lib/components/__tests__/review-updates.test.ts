import { cleanup, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import type { LawhDecision, ReviewKind } from "../../ipc/types";
import { lawhAccess } from "../../lawh/access.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { projectStoredEvent } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import OrcRow from "../canvas/OrcRow.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  Object.assign(daemon.state, initialDaemonState());
});

function complete(stage: string) {
  projectStoredEvent(daemon.state, {
    type: "WORKFLOW.STAGE.COMPLETED", event_id: "done-" + stage, seq: "2", schema_version: 1,
    correlation_id: "run", recorded_at: "2026-12-18T12:00:00Z", tags: [],
    payload: { project_id: "p", workflow_id: "w", stage_id: stage },
  }, []);
}

function setupReview(kind: ReviewKind) {
  daemon.state.threads["p"] = [
    { kind: "review", id: "diff", workflowId: "w", reviewKind: "diff", version: "d1", at: 1 },
    { kind: "review", id: "plan", workflowId: "w", reviewKind: "plan", version: "p1", at: 0 },
  ];
  const round = {
    kind, document_id: "r", subject_id: "subject", verdict: "request_changes", summary: "Add a test",
    issues: [{ id: "issue", severity: "major", description: "Cover the boundary" }],
    reviewers: [], responses: [], changes: [],
  };
  const status = vi.spyOn(daemon, "call").mockResolvedValue({ review_history: [round] });
  return { status, round };
}

it("shows the implementer's reply on the mounted diff review as soon as implementation completes", async () => {
  const { round, status } = setupReview("diff");
  render(OrcRow, { props: { item: daemon.state.threads["p"]![0]! } });
  const toggle = await screen.findByTestId("review-thread-toggle");
  toggle.click();
  status.mockResolvedValue({ review_history: [{ ...round, responses: [{ issueId: "issue", response: "Boundary covered" }] }] });
  complete("implement");
  expect(await screen.findByText("Comment 1 · Boundary covered")).toBeVisible();
  expect(daemon.state.threads["p"]?.find((row) => row.id === "plan")).toMatchObject({ version: "p1" });
});

it.each([
  ["hosted", "diff"], ["hosted", "plan"], ["escalation", "diff"], ["escalation", "plan"],
] as const)("refreshes the %s preview on settlement of its %s review", async (surface, kind) => {
  const { round, status } = setupReview(kind);
  const decision: LawhDecision = {
    id: "task-a", projectId: "p", workflowId: "w", title: "Review", summary: "", url: "",
    status: "pending", at: 0, severity: "normal", options: [], myVote: null, lockedOption: null,
  };
  if (surface === "hosted") {
    vi.spyOn(lawhAccess, "on", "get").mockReturnValue(true);
    decision.documentType = kind === "plan" ? "plan" : "review";
    decision.documentId = "subject";
    daemon.state.decisions = [decision];
    render(OrcRow, { props: { item: {
      kind: "decision", id: "d", decisionId: decision.id, title: decision.title, severity: "normal", at: 1,
    } } });
  } else {
    decision.escalation = {
      reasonCode: null, reason: null, question: null, issues: [], reviews: null, reviewKind: kind, reviewId: "r",
    };
    render(DecisionCard, { props: { decision } });
  }
  const toggle = await screen.findByTestId("review-thread-toggle");
  expect(toggle).toHaveTextContent("Request changes");
  complete(kind === "plan" ? "diff_review" : "plan");
  await tick();
  expect(status).toHaveBeenCalledTimes(1);
  status.mockResolvedValue({ review_history: [{ ...round, settled: "accept" }] });
  complete(kind === "plan" ? "plan" : "diff_review");
  expect(await screen.findByText(/Accepted \(settled\)/)).toBe(toggle);
});
