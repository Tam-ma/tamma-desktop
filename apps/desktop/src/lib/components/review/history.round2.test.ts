import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import ReviewThread from "./ReviewThread.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});
const round = {
  kind: "diff",
  document_id: "review",
  subject_id: "changes",
  verdict: "reject",
  summary: "Needs tests",
  issues: [{ id: "r", severity: "high", description: "Add tests", proposedAction: "Add tests" }],
  reviewers: [],
  responses: [{ issueId: "unmapped", response: "Checked with the reviewer" }],
  changes: ["Updated the tests"],
};

it("retries a failed read and renders the response on the requested changes only", async () => {
  const call = vi
    .spyOn(daemon, "call")
    .mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValue({
      review_history: [
        { ...round, kind: "plan", summary: "Unrelated plan" },
        round,
        { ...round, document_id: "next", summary: "Newer changes" },
      ],
    });
  render(ReviewThread, { workflowId: "w", kind: "diff", documentId: "review", expanded: true });
  await fireEvent.click(await screen.findByTestId("review-thread-retry"));
  expect(await screen.findByTestId("review-thread-toggle")).toHaveTextContent("Changes · Reject · 1 comment");
  expect(screen.getAllByText("Add tests", { exact: false })).toHaveLength(1);
  expect(screen.getByText("Implementer response")).toBeVisible();
  expect(screen.getByText("Checked with the reviewer")).toBeVisible();
  expect(screen.queryByText("Unrelated plan")).toBeNull();
  expect(screen.queryByText("Newer changes")).toBeNull();
  expect(call).toHaveBeenLastCalledWith({ op: "workflow_status", workflow_id: "w" });
});

it.each(["resolve", "reject"])("ignores a late %s from a different workflow", async (disposition) => {
  let resolve!: (value: unknown) => void;
  let reject!: (reason: Error) => void;
  const old = new Promise((yes, no) => {
    resolve = yes;
    reject = no;
  });
  vi.spyOn(daemon, "call")
    .mockReturnValueOnce(old)
    .mockResolvedValue({
      review_history: [
        {
          ...round,
          settled: "accept",
          responses: null,
          changes: ["Kept the change"],
          reviewers: [
            { provider: "local-tool", account: "Team", summary: "Current result", verdict: "reject", issues: [] },
          ],
        },
      ],
    });
  const view = render(ReviewThread, { workflowId: "old", kind: "diff", expanded: true });
  await view.rerender({ workflowId: "new" });
  await screen.findByText("Current result");
  if (disposition === "resolve") resolve({});
  else reject(new Error("old failure"));
  await tick();
  expect(screen.getByText("Current result")).toBeVisible();
  expect(screen.queryByTestId("review-thread-retry")).toBeNull();
  expect(screen.getByText("Kept the change")).toBeVisible();
});

it("waits quietly when status has no history or the selected subject is missing", async () => {
  const request = vi
    .spyOn(daemon, "call")
    .mockResolvedValueOnce({})
    .mockResolvedValue({ review_history: [round] });
  const view = render(ReviewThread, { workflowId: "w", kind: "diff", expanded: true });
  await waitFor(() => expect(request).toHaveBeenCalledOnce());
  expect(screen.getByText("Waiting for the review.")).toBeVisible();
  await view.rerender({ documentId: "not-present", expanded: false });
  expect(screen.queryByTestId("review-thread-toggle")).toBeNull();
  expect(screen.queryByText("Waiting for the review.")).toBeNull();
});

it("numbers matched replies on a plan review and renders findings without suggested actions", async () => {
  vi.spyOn(daemon, "call").mockResolvedValue({
    review_history: [
      {
        ...round,
        kind: "plan",
        issues: [{ id: "q-1", severity: "high", description: "Examples are missing" }],
        responses: [{ issueId: "q-1", response: "Added examples" }],
        changes: [],
      },
    ],
  });
  render(ReviewThread, { workflowId: "wf", kind: "plan", expanded: true });
  expect(await screen.findByText("Planner response")).toBeVisible();
  expect(screen.getByText("Comment 1 · Added examples")).toBeVisible();
  expect(screen.getByText(/Examples are missing/)).toBeVisible();
});

it("keeps a failed refresh retryable and clears history immediately for a different document", async () => {
  vi.spyOn(daemon, "call")
    .mockResolvedValueOnce({ review_history: [round] })
    .mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValueOnce({ review_history: [{ ...round, verdict: "approve" }] })
    .mockReturnValue(new Promise(() => {}));
  const view = render(ReviewThread, { workflowId: "w", kind: "diff", documentId: "review", version: "1" });
  const toggle = await screen.findByTestId("review-thread-toggle");
  await view.rerender({ version: "2" });
  const retry = await screen.findByTestId("review-thread-retry");
  expect(toggle).toBeInTheDocument();
  await fireEvent.click(retry);
  expect(await screen.findByText(/Changes · Approve/)).toBe(toggle);
  expect(screen.queryByTestId("review-thread-retry")).toBeNull();

  await view.rerender({ documentId: "other" });
  expect(toggle).not.toBeInTheDocument();
  expect(screen.queryByTestId("review-thread-toggle")).toBeNull();
});
