import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { trend, type UsageRecord } from "../../usage/model";
import FailoverChain from "./FailoverChain.svelte";
import ContextBar from "./ContextBar.svelte";
import TrendChart from "./TrendChart.svelte";

afterEach(cleanup);

it("moves the compaction warning with the provider threshold and removes it when unknown", async () => {
  const context = { usedTokens: 80, limitTokens: 100, compactAtTokens: 75 };
  const view = render(ContextBar, { props: { context } });
  expect(screen.getByRole("img", { name: "Context window 80% used, auto-compacts at 75%" })).toBeVisible();
  expect(screen.getByTestId("compaction-tick")).toHaveStyle({ left: "75%" });
  await view.rerender({ context: { ...context, compactAtTokens: null } });
  expect(screen.queryByTestId("compaction-tick")).toBeNull();
  expect(screen.getByRole("img", { name: "Context window 80% used" })).toBeVisible();
});

it("shows priced hourly usage on hover and restores the range total on leave", async () => {
  const now = Date.UTC(2026, 0, 2, 14);
  const record: UsageRecord = {
    at: now, id: "a", account: "work", provider: "test", model: "offline",
    environment: "local", session: "one", speed: "standard", input: 8, output: 2,
    cacheRead: 0, cacheWrite: 0, reportedUsd: 0.25,
  };
  const points = trend([record, { ...record, id: "b", at: now - 3600000 }], "24h", now);
  const view = render(TrendChart, { props: { points } });
  expect(screen.getByText("20 tokens in range")).toBeVisible();
  const chart = screen.getByRole("img", { name: "Usage trend: 24 buckets" });
  const latest = chart.querySelectorAll("rect")[23]!;
  await fireEvent.mouseEnter(latest);
  expect(view.container.querySelector("figcaption")).toHaveTextContent(/14:00 · 10 tokens · \$0\.25/);
  await fireEvent.mouseLeave(latest);
  expect(screen.getByText("20 tokens in range")).toBeVisible();
  await view.rerender({ points: [] });
  expect(screen.getByText("0 tokens in range")).toBeVisible();
});

function simulation(account: string) {
  return { selected: { instance_id: account, model: "fast" }, decisions: [
    { instance_id: account, position: 1, model: "fast", eligible: true },
  ] };
}

it("displays the selected role's dry-run result or its error", async () => {
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const op = (args as { op: DaemonOp }).op;
    if (op.op !== "routing_simulate") throw new Error("unexpected operation");
    if (op.role === "planner") throw new Error("planner unavailable");
    return simulation(op.role + "-account");
  });
  render(FailoverChain, { props: { now: 0 } });
  await screen.findByText("coder-account");
  await fireEvent.click(screen.getByRole("radio", { name: "reviewer" }));
  expect(screen.getByTestId("chain-step")).toHaveTextContent("reviewer-account");
  expect(screen.getByTestId("chain-step")).toHaveAttribute("data-chosen", "true");
  await fireEvent.click(screen.getByRole("radio", { name: "planner" }));
  expect(screen.getByRole("alert")).toHaveTextContent("planner unavailable");
  expect(screen.queryByTestId("chain-step")).toBeNull();
});

// BUG: an earlier request can overwrite the selected role's rows after it finishes.
it.fails("keeps reviewer results when the initial coder simulation arrives last", async () => {
  let finishCoder!: (raw: unknown) => void;
  const pending = new Promise((resolve) => { finishCoder = resolve; });
  vi.spyOn(daemon, "request").mockImplementation((_cmd, args) => {
    const op = (args as { op: DaemonOp }).op;
    if (op.op !== "routing_simulate") throw new Error("unexpected operation");
    return op.role === "coder" ? pending : Promise.resolve(simulation(op.role + "-account"));
  });
  render(FailoverChain, { props: { now: 0 } });
  await fireEvent.click(screen.getByRole("radio", { name: "reviewer" }));
  await screen.findByText("reviewer-account");
  finishCoder(simulation("coder-account"));
  await pending;
  await tick();
  expect(screen.getByRole("radio", { name: "reviewer" })).toHaveAttribute("aria-checked", "true");
  expect(screen.getByTestId("chain-step")).toHaveTextContent("reviewer-account");
});
