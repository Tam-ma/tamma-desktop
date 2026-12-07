import { cleanup, render, screen } from "@testing-library/svelte";
import { createRawSnippet, tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import VirtualStream from "./VirtualStream.svelte";

type Row = { id: string };
const row = createRawSnippet<[Row]>((get) => ({ render: () => "<p>" + get().id + "</p>" }));
const items = Array.from({ length: 20 }, (_, i) => ({ id: "row-" + i }));
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

function layout(contentHeight: number) {
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(300);
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockReturnValue(contentHeight);
  const offsets = new WeakMap<Element, number>();
  vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: Element) { return offsets.get(this) ?? 0; });
  vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: Element, top: number) { offsets.set(this, top); });
}

it("pins to the newest row and removes its scroll-intent listeners on unmount in a webview without ResizeObserver", async () => {
  vi.stubGlobal("ResizeObserver", undefined);
  layout(1200);
  const view = render(VirtualStream<Row>, { props: { items, row, label: "History", followTail: true, testId: "stream" } });
  await tick();
  const stream = screen.getByTestId("stream");
  expect(stream.scrollTop).toBe(900);
  const removed = vi.spyOn(stream, "removeEventListener");
  view.unmount();
  expect(removed.mock.calls.map(([type]) => type)).toEqual(expect.arrayContaining(["wheel", "pointerdown", "touchstart", "keydown"]));
});
