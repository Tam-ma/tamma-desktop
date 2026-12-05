import { render } from "@testing-library/svelte";
import { createRawSnippet, flushSync, tick } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import VirtualStream from "../primitives/VirtualStream.svelte";

type Row = { id: string; text: string };

const row = createRawSnippet<[Row]>((item) => ({
  render: () => `<p class="row">${item().text}</p>`,
}));

const rows = (n: number): Row[] => Array.from({ length: n }, (_, i) => ({ id: `r${i}`, text: `row ${i}` }));

describe("VirtualStream", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("mounts only a bounded window of a 10k-row history", () => {
    const { container } = render(VirtualStream<Row>, {
      props: { items: rows(10_000), row, label: "stream", followTail: false },
    });
    flushSync();
    const mounted = container.querySelectorAll("[data-row-id]").length;
    expect(mounted).toBeGreaterThan(0);
    expect(mounted).toBeLessThanOrEqual(60);
    expect(container.querySelector("[role=log]")).toHaveAttribute("aria-label", "stream");
  });

  it("keys rows by item id", () => {
    const { container } = render(VirtualStream<Row>, {
      props: { items: rows(5), row, label: "stream", followTail: false },
    });
    flushSync();
    const ids = [...container.querySelectorAll("[data-row-id]")].map((el) => el.getAttribute("data-row-id"));
    expect(ids).toEqual(["r0", "r1", "r2", "r3", "r4"]);
  });

  it("reflects appended items without remounting existing rows", async () => {
    const items = rows(3);
    const { container, rerender } = render(VirtualStream<Row>, {
      props: { items, row, label: "stream", followTail: false },
    });
    flushSync();
    const first = container.querySelector('[data-row-id="r0"]');
    await rerender({ items: [...items, { id: "r3", text: "row 3" }] });
    flushSync();
    expect(container.querySelector('[data-row-id="r3"]')).not.toBeNull();
    expect(container.querySelector('[data-row-id="r0"]')).toBe(first);
  });

  it("keeps scrollToId pending until target arrives in items, then scrolls and acknowledges once", async () => {
    const viewportH = 300;
    const rowH = 50;
    const scrollOffsets = new WeakMap<Element, number>();

    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.getAttribute("data-testid") === "deferred-scroll-stream" ? viewportH : 0;
    });
    vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
      if (this.getAttribute("data-testid") === "deferred-scroll-stream") return viewportH;
      return this.hasAttribute("data-row-id") ? rowH : 0;
    });
    vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
      return parseFloat((this.firstElementChild as HTMLElement | null)?.style.height ?? "") || 0;
    });
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const h = this.hasAttribute("data-row-id") ? rowH : 0;
      return { width: 500, height: h, top: 0, left: 0, right: 500, bottom: h, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
    });
    vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
      return Math.min(scrollOffsets.get(this) ?? 0, Math.max(0, this.scrollHeight - this.clientHeight));
    });
    vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, value: number) {
      scrollOffsets.set(this, value);
    });
    const scrollToSpy = vi.spyOn(Element.prototype, "scrollTo").mockImplementation(function (
      this: HTMLElement,
      opts: ScrollToOptions | number,
    ) {
      if (typeof opts === "object" && opts?.top !== undefined) this.scrollTop = opts.top;
    });

    const onScrolled = vi.fn();
    const { container, rerender } = render(VirtualStream<Row>, {
      props: {
        items: rows(10),
        row,
        label: "stream",
        estimateSize: rowH,
        followTail: true,
        scrollToId: "r40" as string | null,
        onScrolled,
        testId: "deferred-scroll-stream",
      },
    });
    flushSync();
    await tick();

    // Target r40 is not yet loaded: must remain pending and not acknowledge.
    expect(onScrolled).not.toHaveBeenCalled();

    // Intermediate items update still missing r40: must remain pending.
    await rerender({ items: rows(25), scrollToId: "r40" });
    flushSync();
    await tick();
    expect(onScrolled).not.toHaveBeenCalled();

    // Target r40 arrives in items: scrolls to target, stays unpinned, and acknowledges once.
    await rerender({ items: rows(80), scrollToId: "r40" });
    flushSync();
    await tick();
    expect(onScrolled).toHaveBeenCalledTimes(1);
    expect(scrollToSpy).toHaveBeenCalled();
    expect(container.querySelector('[data-testid="virtual-stream-jump-latest"]')).not.toBeNull();
    const scroller = container.querySelector('[data-testid="deferred-scroll-stream"]') as HTMLElement;
    expect(scroller.scrollTop).toBeGreaterThanOrEqual(40 * rowH - rowH);
    expect(scroller.scrollTop).toBeLessThanOrEqual(40 * rowH + rowH);

    // Further items arriving before consumer clears scrollToId must not re-acknowledge.
    await rerender({ items: rows(85), scrollToId: "r40" });
    flushSync();
    await tick();
    expect(onScrolled).toHaveBeenCalledTimes(1);

    // Clearing scrollToId and jumping again re-triggers scroll and acknowledgement.
    await rerender({ items: rows(85), scrollToId: null });
    flushSync();
    await rerender({ items: rows(85), scrollToId: "r40" });
    flushSync();
    await tick();
    expect(onScrolled).toHaveBeenCalledTimes(2);
  });
});
