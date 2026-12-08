import { cleanup, render, screen } from "@testing-library/svelte";
import { createRawSnippet, tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import VirtualStream from "./VirtualStream.svelte";

type Row = { id: string };
const row = createRawSnippet<[Row]>(get => ({ render: () => "<span>" + get().id + "</span>" }));
const items = [{ id: "one" }, { id: "two" }];
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("acknowledges a present row and resumes following the tail after a project reset", async () => {
  // A thread taller than the view (jsdom lays nothing out), so the jump leaves the tail.
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockReturnValue(2000);
  const onScrolled = vi.fn();
  const view = render(VirtualStream<Row>, { items, row, label: "Thread", scrollToId: "one", onScrolled });
  expect(onScrolled).toHaveBeenCalledOnce();
  expect(screen.getByTestId("virtual-stream-jump-latest")).toBeVisible();
  await view.rerender({ scrollToId: null, resetScrollKey: 2 });
  await tick();
  expect(screen.queryByTestId("virtual-stream-jump-latest")).toBeNull();
  expect(screen.getByRole("log")).toHaveTextContent("two");
});

it("keeps an unloaded jump available until the history includes its row", async () => {
  let pending: string | null = "later";
  const view = render(VirtualStream<Row>, { items, row, label: "Thread", scrollToId: pending,
    onScrolled: () => { pending = null; } });
  expect(pending).toBe("later");
  await view.rerender({ items: [...items, { id: "later" }], scrollToId: pending });
  expect(pending).toBeNull();
});

it("a jump to a row in a thread shorter than the view keeps following the tail", () => {
  // Nothing can scroll, so no scroll event comes to say the view is still at the end.
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockReturnValue(100);
  const onScrolled = vi.fn();
  render(VirtualStream<Row>, { items, row, label: "Thread", scrollToId: "one", onScrolled });
  expect(onScrolled).toHaveBeenCalledOnce();
  expect(screen.queryByTestId("virtual-stream-jump-latest")).toBeNull();
});
