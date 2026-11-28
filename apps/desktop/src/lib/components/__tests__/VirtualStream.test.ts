import { render } from "@testing-library/svelte";
import { createRawSnippet, flushSync } from "svelte";
import { describe, expect, it } from "vitest";
import VirtualStream from "../primitives/VirtualStream.svelte";

type Row = { id: string; text: string };

const row = createRawSnippet<[Row]>((item) => ({
  render: () => `<p class="row">${item().text}</p>`,
}));

const rows = (n: number): Row[] => Array.from({ length: n }, (_, i) => ({ id: `r${i}`, text: `row ${i}` }));

describe("VirtualStream", () => {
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
});
