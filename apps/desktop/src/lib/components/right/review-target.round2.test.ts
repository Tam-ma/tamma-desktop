import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import PrPanel from "./PrPanel.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it.each([true, false])(
  "shows read and stack failures and recovers on refresh (Error instance %s)",
  async (asError) => {
    let unavailable = true;
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: { op: string } };
      if (unavailable) throw asError ? new Error("Unavailable") : "Unavailable";
      if (op.op === "pr_read")
        return { pr: { number: 2, title: "Update", head_sha: "abcdefg" }, readiness: { blockers: ["review"] } };
      return {};
    });
    const view = render(PrPanel, { repo: null, number: 2, stackId: "project" });
    expect(screen.getByText(/link doesn't name a forge repository/)).toBeVisible();
    await view.rerender({ repo: "test/project" });
    expect(await screen.findByRole("alert")).toHaveTextContent("Unavailable");
    expect(await screen.findByText("No stack for this branch (Unavailable).")).toBeVisible();
    unavailable = false;
    await fireEvent.click(screen.getByLabelText("Refresh PR status"));
    expect(await screen.findByText("#2 Update")).toBeVisible();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByRole("button", { name: "Add comment on abcdefg" })).toBeEnabled();
  },
);

// Regression guard (fixed on main): previously a slow response for the previous pull request overwrites the newly selected one.
it("keeps the displayed title and review head bound to the currently selected pull request", async () => {
  let finish!: (value: unknown) => void;
  const stale = new Promise((resolve) => {
    finish = resolve;
  });
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: { op: string; number?: number } };
    if (op.op === "pr_read" && op.number === 1) return stale;
    if (op.op === "pr_read") return { pr: { number: 2, title: "Current", head_sha: "current-head" } };
    return {};
  });
  const view = render(PrPanel, { repo: "test/project", number: 1, stackId: "project" });
  await view.rerender({ number: 2 });
  await screen.findByText("#2 Current");
  finish({ pr: { number: 1, title: "Previous", head_sha: "old-head" } });
  await new Promise<void>((resolve) => {
    setImmediate(resolve);
  });
  await tick();
  expect(screen.getByTestId("pr-panel")).toHaveTextContent("#2 Current");
  expect(screen.getByRole("button", { name: "Add comment on current" })).toBeEnabled();
});
