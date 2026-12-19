import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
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

it("keeps the same collapsed review and history when scrolling far down the exchange and back", async () => {
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
    return this.hasAttribute("data-virtual-scroller") ? 80 : 22;
  });
  const call = vi.spyOn(daemon, "call").mockResolvedValue({
    review_history: [{
      kind: "diff", document_id: "r", subject_id: "diff", verdict: "approve",
      summary: "Ready to ship", reviewers: [], changes: [], responses: [], issues: [],
    }],
  });
  const lines = Array.from({ length: 120 }, (_, i) => ({
    id: String(i), who: "user" as const, at: i, text: `Note ${i}`,
  }));
  render(SubThreadView, { sub: {
    id: "w:diff_review", workflowId: "w", projectId: "p", agent: "reviewer",
    title: "Review changes", status: "waiting", lines,
  } });
  const toggle = await screen.findByTestId("review-thread-toggle");
  await fireEvent.click(toggle);
  expect(toggle.closest("details")!.open).toBe(false);
  const viewport = screen.getByRole("log");
  viewport.scrollTop = 1600;
  await fireEvent.scroll(viewport);
  expect(screen.queryByText(/Note 0$/)).toBeNull();
  expect(screen.getByText(/Note 72$/)).toBeVisible();
  viewport.scrollTop = 0;
  await fireEvent.scroll(viewport);
  const restored = await screen.findByTestId("review-thread-toggle");
  expect(call).toHaveBeenCalledTimes(1);
  expect(restored.closest("details")!.open).toBe(false);
});
