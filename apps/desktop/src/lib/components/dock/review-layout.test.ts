import { cleanup, render, screen, within } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import SubThreadView from "./SubThreadView.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it.each([false, true])("gives the expanded review and exchanges one dock viewport (message present: %s)", async (hasMessage) => {
  vi.spyOn(daemon, "call").mockResolvedValue({
    review_history: [{
      kind: "diff", document_id: "r", subject_id: "diff", verdict: "request_changes",
      summary: "Cover the boundary", reviewers: [], changes: [], responses: [],
      issues: [{ id: "one", severity: "major", description: "Test midnight" }],
    }],
  });
  const lines = hasMessage ? [{ id: "note", who: "user" as const, at: 1, text: "What about DST?" }] : [];
  render(SubThreadView, { sub: {
    id: "w:diff_review", workflowId: "w", projectId: "p", agent: "reviewer",
    title: "Review changes", status: "waiting", lines,
  } });

  const toggle = await screen.findByTestId("review-thread-toggle");
  expect(toggle.closest("details")!.open).toBe(true);
  // A separate empty flex-1 log used half the dock, leaving just 36 px for the review.
  const viewport = screen.getByRole("log");
  expect(viewport).toContainElement(toggle);
  expect(within(viewport).getByText("Cover the boundary")).toBeVisible();
  expect(within(viewport).getByText(/Test midnight/)).toBeVisible();
  if (hasMessage) expect(within(viewport).getByText(/What about DST/)).toBeVisible();
});
