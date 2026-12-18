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

it("keeps the visible exchange anchored when a pending review loads above it", async () => {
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
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(88);
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(() => height + 120 * 22);
  vi.spyOn(Element.prototype, "scrollTo").mockImplementation(function (this: Element, opts: ScrollToOptions | number) {
    if (typeof opts === "object" && opts.top !== undefined) this.scrollTop = opts.top;
  });
  let resolve!: (response: unknown) => void;
  vi.spyOn(daemon, "call").mockImplementation(() => new Promise((done) => { resolve = done; }));
  const lines = Array.from({ length: 120 }, (_, i) => ({
    id: "msg-" + i, who: "user" as const, at: i, text: "message " + i,
  }));
  render(SubThreadView, { sub: {
    id: "w:diff_review", workflowId: "w", projectId: "p", agent: "reviewer",
    title: "Review", status: "waiting", lines,
  } });
  const log = screen.getByRole("log");
  const header = log.querySelector(".flow-root")!;
  async function measure(px: number) {
    height = px;
    const sizes = [{ blockSize: px, inlineSize: 800 }];
    watched.get(header)!({
      target: header, borderBoxSize: sizes, contentBoxSize: sizes,
      devicePixelContentBoxSize: sizes, contentRect: new DOMRect(0, 0, 800, px),
    });
    await tick();
  }
  await measure(22);
  expect(log.scrollTop).toBe(0);
  log.scrollTop = 132;
  await fireEvent.scroll(log);
  expect(screen.getByText(/message 5$/)).toBeVisible();

  resolve({ review_history: [{
    kind: "diff", document_id: "r", subject_id: "diff", verdict: "approve", summary: "Report",
    reviewers: [], issues: [], changes: [], responses: [],
  }] });
  await screen.findByTestId("review-thread-toggle");
  await measure(462);
  expect(log.scrollTop).toBe(572);
  log.scrollTop = height + 80 * 22;
  await fireEvent.scroll(log);
  expect(screen.getByText(/message 80$/)).toBeVisible();
  expect(screen.queryByText(/message 5$/)).toBeNull();
  const first = log.querySelector("[data-row-id]")!;
  expect(first.getAttribute("data-row-id")).toBe("msg-72");
  expect(first.parentElement?.style.transform).toBe("translateY(1584px)");

  await measure(22);
  expect(log.scrollTop).toBe(22 + 80 * 22);
  log.scrollTop = 12;
  await fireEvent.scroll(log);
  await measure(462);
  expect(log.scrollTop).toBe(12);
});
