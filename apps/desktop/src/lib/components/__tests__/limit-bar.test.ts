import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, describe, expect, it } from "vitest";
import LimitBar from "../usage/LimitBar.svelte";

const local = (y: number, mo: number, d: number, h: number, mi: number) => new Date(y, mo - 1, d, h, mi).getTime();
const NOW = local(2026, 12, 1, 9, 0);

afterEach(cleanup);

describe("an account's limit bar", () => {
  it("shows the bar and when it resets", () => {
    render(LimitBar, { limit: { state: "ok", usedPct: 41.6, window: "weekly", resetsAt: local(2026, 12, 3, 23, 39), source: "exact", checkedAt: NOW, stale: false }, now: NOW });
    expect(screen.getByTestId("limit-bar")).toHaveAttribute("data-state", "ok");
    expect(screen.getByTestId("limit-bar-fill")).toHaveStyle({ width: "42%" });
    expect(screen.getByTestId("limit-text")).toHaveTextContent("42% used · resets Thu 23:39");
    expect(screen.getByText("Weekly")).toBeInTheDocument();
    expect(screen.queryByTestId("limit-badge-near")).toBeNull();
  });

  it("warns when nearly used up", () => {
    render(LimitBar, { limit: { state: "near", usedPct: 93, window: "5h", resetsAt: local(2026, 12, 1, 23, 39), source: "exact", checkedAt: NOW, stale: false }, now: NOW });
    expect(screen.getByTestId("limit-badge-near")).toHaveTextContent("Nearly used up");
    expect(screen.getByTestId("limit-text")).toHaveTextContent("93% used · resets Tue 23:39");
  });

  it("says Out until <date time> when used up, and marks an estimated time", () => {
    render(LimitBar, { limit: { state: "out", usedPct: 100, window: "monthly", resetsAt: local(2026, 12, 9, 23, 39), source: "estimated", checkedAt: NOW, stale: false }, now: NOW });
    expect(screen.getByTestId("limit-badge-out")).toHaveTextContent("Out");
    expect(screen.getByTestId("limit-text")).toHaveTextContent("Out until Wed 9 Dec 23:39 · estimated");
    expect(screen.getByTestId("limit-bar-fill")).toHaveStyle({ width: "100%" });
  });

  it("says plainly when the reset time or the usage is unknown", () => {
    const { unmount } = render(LimitBar, { limit: { state: "out", usedPct: 100, window: null, resetsAt: null, source: "unknown", checkedAt: NOW, stale: false }, now: NOW });
    expect(screen.getByTestId("limit-text")).toHaveTextContent("Out of usage · reset time unknown");
    unmount();
    render(LimitBar, { limit: null, now: NOW });
    expect(screen.getByTestId("limit-text")).toHaveTextContent("Usage unknown");
    expect(screen.getByText("This account hasn't reported its usage yet")).toBeInTheDocument();
    expect(screen.queryByTestId("limit-bar-fill")).toBeNull();
  });
});
