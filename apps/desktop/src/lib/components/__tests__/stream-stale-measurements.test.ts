/**
 * A jump to a row whose index changed in the same flush (rows removed above it) must use the
 * row's new start, even when the view sits exactly at the old layout's start for that index
 * (which the "already in place" check would otherwise take as no scroll needed).
 * `@tanstack/virtual-core` rebuilds its measurements lazily, so `scrollToRow` reads
 * `getTotalSize()` before `measurementsCache` (Neon review of e0562317). Today Svelte's render
 * effect rebuilds them first; this pins the behaviour if that order ever changes.
 */
import { cleanup, fireEvent, render } from "@testing-library/svelte";
import { createRawSnippet, flushSync, tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import VirtualStream from "../primitives/VirtualStream.svelte";

type Row = { id: string };
const row = createRawSnippet<[Row]>((item) => ({ render: () => `<p>${item().id}</p>` }));

const TALL = 150;
const SHORT = 50;
const tall = Array.from({ length: 10 }, (_, i) => ({ id: `A${i}` }));
const short = Array.from({ length: 30 }, (_, i) => ({ id: `B${i}` }));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("scrolls to the row's new start when rows above it went in the same flush", async () => {
  let viewport = 10_000;
  const offsets = new WeakMap<Element, number>();
  const isStream = (el: Element) => el.hasAttribute("data-virtual-scroller");
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
    return isStream(this) ? viewport : 0;
  });
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
    if (isStream(this)) return viewport;
    const id = this.getAttribute("data-row-id");
    return id === null ? 0 : id.startsWith("A") ? TALL : SHORT;
  });
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
    return parseFloat((this.firstElementChild as HTMLElement | null)?.style.height ?? "") || 0;
  });
  vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
    return Math.min(offsets.get(this) ?? 0, Math.max(0, this.scrollHeight - this.clientHeight));
  });
  vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, value: number) {
    offsets.set(this, value);
  });
  const scrollTo = vi.spyOn(Element.prototype, "scrollTo").mockImplementation(function (this: HTMLElement, opts: ScrollToOptions | number) {
    if (typeof opts === "object" && opts.top !== undefined) this.scrollTop = opts.top;
  });

  // A view tall enough to mount and measure every row, then a normal one.
  const { container, rerender } = render(VirtualStream<Row>, {
    props: { items: [...tall, ...short], row, label: "stream", estimateSize: SHORT, followTail: false, scrollToId: null as string | null },
  });
  flushSync();
  await tick();
  viewport = 300;
  const stream = container.querySelector<HTMLElement>("[data-virtual-scroller]")!;

  // Sit exactly where row 15 (B5) starts in the old layout: 10 tall rows + 5 short ones.
  const oldStart = 10 * TALL + 5 * SHORT;
  stream.scrollTop = oldStart;
  await fireEvent.scroll(stream);
  expect(stream.scrollTop).toBe(oldStart);
  scrollTo.mockClear();

  // In one flush: five tall rows above go, and the view jumps to B10, now row 15.
  await rerender({ items: [...tall.slice(5), ...short], scrollToId: "B10" });
  flushSync();
  await tick();

  const newStart = 5 * TALL + 10 * SHORT;
  expect(newStart).not.toBe(oldStart);
  expect(scrollTo).toHaveBeenCalled();
  expect(stream.scrollTop).toBe(newStart);
});
