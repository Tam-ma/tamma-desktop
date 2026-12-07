import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { createRawSnippet, tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import VirtualStream from "./VirtualStream.svelte";

const row = createRawSnippet<[{ id: string }]>(() => ({ render: () => "<p>Message</p>" }));
const items = Array.from({ length: 20 }, (_, i) => ({ id: "row-" + i }));
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.useRealTimers(); });

it.each([
  ["wheel", "", true], ["pointerdown", "", true], ["touchstart", "", true],
  ["keydown", "PageUp", true], ["keydown", "a", false],
] as const)("handles %s %s while a tail pin is pending", async (type, key, cancelsPin) => {
  vi.useFakeTimers();
  let contentHeight = 1200;
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(300);
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(() => contentHeight);
  const offsets = new WeakMap<Element, number>();
  vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: Element) { return offsets.get(this) ?? 0; });
  vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: Element, top: number) { offsets.set(this, top); });
  render(VirtualStream<{ id: string }>, { props: { items, row, label: "History", followTail: true, testId: "stream" } });
  await tick();
  const stream = screen.getByTestId("stream");
  expect(stream.scrollTop).toBe(900);
  // Layout can grow after the synchronous pin and before its animation-frame follow-up.
  contentHeight = 1400;
  if (type === "keydown") await fireEvent.keyDown(stream, { key });
  else await fireEvent(stream, new Event(type, { bubbles: true }));
  await vi.advanceTimersByTimeAsync(40);
  expect(stream.scrollTop).toBe(cancelsPin ? 900 : 1100);
});
