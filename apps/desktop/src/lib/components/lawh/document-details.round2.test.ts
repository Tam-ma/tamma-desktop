import { cleanup, render, screen, waitFor, fireEvent } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { normalizeLawhDecision } from "../../lawh/decisions";
import { daemon } from "../../stores/daemon.svelte";
import DocumentPreview from "./DocumentPreview.svelte";
import DecisionCard from "./DecisionCard.svelte";

const base = normalizeLawhDecision({ decisionId: "gate", projectId: "project" })!;
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("stops loading after a document read failure and renders its inline replacement", async () => {
  daemon.connection.phase = "connected";
  const load = vi.spyOn(daemon, "loadDecisionDocument").mockRejectedValue(new Error("offline"));
  const { rerender } = render(DocumentPreview, { decision: { ...base, documentId: "doc" } });
  expect(screen.getByTestId("decision-doc-loading")).toBeVisible();
  await waitFor(() => expect(screen.queryByTestId("decision-doc-loading")).toBeNull());
  expect(load).toHaveBeenCalledExactlyOnceWith("gate");
  const documentBody = {
    markdown: "Implementation details",
    verdict: "request_changes",
    tasks: [
      { id: "one", title: "Build" },
      { title: "Verify", depends_on: ["one"] },
    ],
  };
  await rerender({ decision: { ...base, documentId: "doc", documentBody }, hideVerdict: true });
  const preview = screen.getByTestId("decision-document");
  expect(preview).toHaveTextContent("Implementation details");
  expect(preview).toHaveTextContent("Build");
  expect(preview).toHaveTextContent("Verify");
  expect(preview).not.toHaveTextContent("Verdict");
});
it("shows the locked task option, its explanation and the person who decided", () => {
  render(DecisionCard, {
    decision: {
      ...base,
      source: "task",
      taskKind: "acceptance",
      status: "decided",
      lockedOption: "approve",
      decidedBy: { who: "Reviewer", surface: "Desktop", at: 1 },
      options: [
        { id: "approve", label: "Approve change", detail: "Release after review.", recommended: true, votes: 1 },
        { id: "decline", label: "Decline", recommended: false, votes: 0 },
      ],
    },
  });
  expect(screen.getByText("Release after review.")).toBeVisible();
  expect(screen.getByTestId("decided-by")).toHaveTextContent(/Reviewer.*Desktop/);
  expect(screen.queryByTestId("decision-option-approve")).toBeNull();
});

it("expands the hygiene proposal for the selected workflow and renders each escalation issue", async () => {
  const call = vi.spyOn(daemon, "call").mockResolvedValue({ files: [] });
  render(DecisionCard, {
    decision: {
      ...base,
      repoHygiene: true,
      workflowId: "wf",
      taskKind: "escalation",
      source: "task",
      summary: "Review both findings.",
      escalation: {
        reasonCode: null,
        reason: "Validation failed",
        question: "Which files should stay?",
        issues: ["Review the generated file", "Keep the guide"],
        reviewKind: null,
        reviewId: null,
        reviews: null,
      },
    },
  });
  const list = screen.getByTestId("decision-escalation-issues");
  expect(list).toHaveTextContent("Review the generated file");
  expect(list).toHaveTextContent("Keep the guide");
  await fireEvent.click(screen.getByTestId("repo-hygiene-show"));
  expect(call).toHaveBeenCalledWith({ op: "repo_hygiene_proposal", workflow_id: "wf" });
  expect(screen.getByTestId("repo-hygiene-show")).toHaveTextContent(/hide/i);
  await fireEvent.click(screen.getByTestId("repo-hygiene-show"));
  expect(screen.getByTestId("repo-hygiene-show")).toHaveTextContent(/show/i);
});

it.each([
  ["plan", [], "The reviewer requested changes."],
  ["diff", ["Clarify the output"], "1 open issue remains"],
  ["diff", ["Clarify the output", "Handle cancellation"], "2 open issues remain"],
] as const)(
  "asks for confirmation before accepting a %s review with %j",
  async (documentType, issues, warning) => {
    const submit = vi.spyOn(daemon, "answerDecision").mockResolvedValue({ state: "committed", settled: true });
    render(DecisionCard, {
      decision: {
        ...base,
        source: "task",
        documentType,
        taskKind: "acceptance",
        documentBody: { verdict: "request_changes", issues },
        options: [
          { id: "accept", label: "Approve", recommended: true, votes: 0 },
          { id: "request_revision", label: "Request changes", recommended: false, votes: 0 },
        ],
      },
    });
    const accept = screen.getByTestId("decision-option-accept");
    expect(screen.getByTestId("decision-option-request_revision")).toHaveClass("btn-primary");
    expect(accept).not.toHaveClass("btn-primary");
    await fireEvent.click(accept);
    expect(screen.getByTestId("decision-request-changes-warning")).toHaveTextContent(warning);
    await fireEvent.click(screen.getByTestId("decision-confirm-cancel"));
    expect(screen.queryByTestId("decision-request-changes-warning")).toBeNull();
    expect(submit).not.toHaveBeenCalled();
    await fireEvent.click(accept);
    await fireEvent.click(screen.getByTestId("decision-confirm-submit"));
    expect(submit).toHaveBeenCalledExactlyOnceWith("gate", "accept", {});
  },
);
