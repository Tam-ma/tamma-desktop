import { cleanup, render, screen } from "@testing-library/svelte";
import { createRawSnippet, tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import VirtualStream from "./VirtualStream.svelte";

type Row = { id: string };
const row = createRawSnippet<[Row]>(get => ({ render: () => "<span>" + get().id + "</span>" }));
const items = [{ id: "one" }, { id: "two" }];
afterEach(cleanup);

it("acknowledges a present row and resumes following the tail after a project reset", async () => {
  const onScrolled = vi.fn();
  const view = render(VirtualStream<Row>, { items, row, label: "Thread", scrollToId: "one", onScrolled });
  expect(onScrolled).toHaveBeenCalledOnce();
  expect(screen.getByTestId("virtual-stream-jump-latest")).toBeVisible();
  await view.rerender({ scrollToId: null, resetScrollKey: 2 });
  await tick();
  expect(screen.queryByTestId("virtual-stream-jump-latest")).toBeNull();
  expect(screen.getByRole("log")).toHaveTextContent("two");
});

// BUG: OrcThread clears its pending jump on acknowledgement even if the target row has not loaded yet.
it.fails("keeps an unloaded jump available until the history includes its row", async () => {
  let pending: string | null = "later";
  const view = render(VirtualStream<Row>, { items, row, label: "Thread", scrollToId: pending,
    onScrolled: () => { pending = null; } });
  expect(pending).toBe("later");
  await view.rerender({ items: [...items, { id: "later" }], scrollToId: pending });
  expect(pending).toBeNull();
});
