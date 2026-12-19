import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import SubThreadView from "./SubThreadView.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("keeps a reader at the end of the exchange there when the review above it shrinks", async () => {
  const watched = new Map<Element, (entry: ResizeObserverEntry) => void>();
  vi.stubGlobal("ResizeObserver", class {
    constructor(private callback: ResizeObserverCallback) {}
    observe(el: Element) { watched.set(el, (entry) => this.callback([entry], this)); }
    unobserve(el: Element) { watched.delete(el); }
    disconnect() {}
  });
  let height = 22;
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
    if (this.hasAttribute("data-virtual-scroller")) return 88;
    return this.matches(".flow-root") ? height : 22;
  });
  // The test setup gives every element a 600 px client height.
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(() => height + 120 * 22);
  vi.spyOn(Element.prototype, "scrollTo").mockImplementation(function (this: Element, opts: ScrollToOptions | number) {
    if (typeof opts === "object" && opts.top !== undefined) this.scrollTop = opts.top;
  });
  vi.spyOn(daemon, "call").mockResolvedValue({ review_history: [{
    kind: "diff", document_id: "r", subject_id: "diff", verdict: "approve", summary: "Report",
    reviewers: [], issues: [], changes: [], responses: [],
  }] });
  const lines = Array.from({ length: 120 }, (_, i) => ({
    id: "msg-" + i, who: "user" as const, at: i, text: "message " + i,
  }));
  render(SubThreadView, { sub: {
    id: "w:diff_review", workflowId: "w", projectId: "p", agent: "reviewer",
    title: "Review", status: "waiting", lines,
  } });
  const log = screen.getByRole("log");
  async function measure(px: number) {
    height = px;
    // The browser clamps scrollTop to the new maximum when content shrinks.
    const max = height + 120 * 22 - 600;
    if (log.scrollTop > max) log.scrollTop = max;
    const sizes = [{ blockSize: px, inlineSize: 800 }];
    const header = [...watched.keys()].find((el) => el.matches(".flow-root"))!;
    watched.get(header)!({
      target: header, borderBoxSize: sizes, contentBoxSize: sizes,
      devicePixelContentBoxSize: sizes, contentRect: new DOMRect(0, 0, 800, px),
    });
    await tick();
  }
  await screen.findByTestId("review-thread-toggle");
  await measure(462);
  log.scrollTop = 462 + 120 * 22 - 600;
  await fireEvent.scroll(log);
  await measure(22);
  expect(log.scrollTop).toBe(22 + 120 * 22 - 600);
});
