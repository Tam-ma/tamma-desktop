import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { modelBreakdown, trend, type UsageRecord } from "../../usage/model";
import FailoverChain from "./FailoverChain.svelte";
import ContextBar from "./ContextBar.svelte";
import ModelDrawer from "./ModelDrawer.svelte";
import TrendChart from "./TrendChart.svelte";
import UsageTab from "./UsageTab.svelte";
import { ui } from "../../stores/ui.svelte";
import { usage } from "../../stores/usage.svelte";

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

it("keeps reviewer results when the initial coder simulation arrives last", async () => {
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

it("renders unknown instead of $0.00 for unpriced usage in UsageTab", async () => {
  const now = Date.UTC(2026, 0, 2, 14);
  const prevUsage = daemon.state.usage;
  const prevEnv = ui.usageEnv;
  const prevRange = ui.usageRange;
  const turnTotalsSpy = vi.spyOn(usage, "turnTotals").mockResolvedValue({
    priceTableVersion: "test",
    total: {
      key: "total",
      turns: 0,
      input: 0,
      output: 0,
      cacheRead: 0,
      cacheWrite: 0,
      reasoning: 0,
      inputNotReported: 0,
      outputNotReported: 0,
      cacheReadNotReported: 0,
      cacheWriteNotReported: 0,
      costUsd: 0,
      listPriceTurns: 0,
      estimatedTurns: 0,
      notReportedTurns: 0,
      priceUnknownTurns: 0,
      incompletePricingTurns: 0,
      costKnownTurns: 0,
      sessionBaselineUnknownTurns: 0,
      includesInterruptedTurns: 0,
      sessionChangedTurns: 0,
      unpricedModels: [],
      durationMs: 0,
      priceTableVersions: [],
    },
    groups: {},
  });
  try {
    ui.usageEnv = "all";
    ui.usageRange = "24h";
    daemon.state.usage = [
      {
        id: "unpriced-turn",
        turnId: "unpriced-turn",
        at: now - 60_000,
        provider: "custom",
        account: "custom:1",
        environment: "local",
        model: "unpriced-model-xyz",
        input: 500,
        output: 200,
        cacheRead: 0,
        cacheWrite: 0,
        speed: "standard",
        session: "s1",
        storedCostUsd: null,
        costSource: "unpriced",
        incompletePricing: true,
      },
    ];
    render(UsageTab, { props: { now } });
    expect(screen.getByTestId("kpi-cost-total")).toHaveTextContent("unknown");
    expect(screen.getByTestId("kpi-cost-total")).not.toHaveTextContent("$0.00");
    expect(screen.getByTestId("model-cost")).toHaveTextContent("unknown");
    expect(screen.getByTestId("model-cost")).not.toHaveTextContent("$0.00");

    // Mixed priced + unpriced usage renders "≥ $X, some unknown" in the KPI total.
    cleanup();
    daemon.state.usage = [
      ...daemon.state.usage,
      {
        id: "priced-turn",
        turnId: "priced-turn",
        at: now - 30_000,
        provider: "claude",
        account: "claude:1",
        environment: "local",
        model: "claude-sonnet-4-5",
        input: 0,
        output: 10,
        cacheRead: 0,
        cacheWrite: 0,
        speed: "standard",
        session: "s1",
        storedCostUsd: 0.25,
        costSource: "model_priced",
      },
    ];
    render(UsageTab, { props: { now } });
    expect(screen.getByTestId("kpi-cost-total")).toHaveTextContent("≥ $0.25, some unknown");

    // Reported turn total ($0.42) with disagreeing splits ($0.30 + $0.20) displays $0.42 and
    // surfaces the "Split doesn't match reported total" notice.
    cleanup();
    daemon.state.usage = [
      {
        id: "mm:0",
        turnId: "mm",
        at: now - 10_000,
        provider: "claude",
        account: "claude:1",
        environment: "local",
        model: "claude-sonnet-4-5",
        input: 0,
        output: 100,
        cacheRead: 0,
        cacheWrite: 0,
        speed: "standard",
        session: "s1",
        storedCostUsd: 0.3,
        costSource: "provider_reported",
        turnCostUsd: 0.42,
        turnCostSource: "provider_reported",
        turnSplitMismatch: true,
      },
      {
        id: "mm:1",
        turnId: "mm",
        at: now - 10_000,
        provider: "claude",
        account: "claude:1",
        environment: "local",
        model: "claude-haiku-4-5",
        input: 0,
        output: 1000,
        cacheRead: 0,
        cacheWrite: 0,
        speed: "standard",
        session: "s1",
        storedCostUsd: 0.2,
        costSource: "provider_reported",
        turnCostUsd: 0.42,
        turnCostSource: "provider_reported",
        turnSplitMismatch: true,
      },
    ];
    render(UsageTab, { props: { now } });
    expect(screen.getByTestId("kpi-cost-total")).toHaveTextContent("$0.42");
    expect(screen.getByTestId("split-mismatch")).toHaveTextContent("Split doesn't match reported total");
  } finally {
    daemon.state.usage = prevUsage;
    ui.usageEnv = prevEnv;
    ui.usageRange = prevRange;
    turnTotalsSpy.mockRestore();
  }
});

it("renders unknown and incomplete cost on TrendChart hover for unpriced and mixed hours", async () => {
  const now = Date.UTC(2026, 0, 2, 14);
  const unpriced: UsageRecord = {
    at: now,
    id: "u1",
    account: "work",
    provider: "test",
    model: "unknown-model",
    environment: "local",
    session: "one",
    speed: "standard",
    input: 100,
    output: 50,
    cacheRead: 0,
    cacheWrite: 0,
    storedCostUsd: null,
    costSource: "unpriced",
    incompletePricing: true,
  };
  const priced: UsageRecord = {
    at: now - 3_600_000,
    id: "p1",
    account: "work",
    provider: "test",
    model: "claude-sonnet-4-5",
    environment: "local",
    session: "one",
    speed: "standard",
    input: 0,
    output: 10,
    cacheRead: 0,
    cacheWrite: 0,
    storedCostUsd: 0.25,
    costSource: "model_priced",
  };
  const unpricedPrevHour: UsageRecord = { ...unpriced, id: "u2", at: now - 3_600_000 };
  const points = trend([unpriced, priced, unpricedPrevHour], "24h", now);
  const view = render(TrendChart, { props: { points } });
  const chart = screen.getByRole("img", { name: "Usage trend: 24 buckets" });
  const rects = chart.querySelectorAll("rect");
  await fireEvent.mouseEnter(rects[23]!);
  expect(view.container.querySelector("figcaption")).toHaveTextContent(/14:00 · 150 tokens · unknown/);
  expect(view.container.querySelector("figcaption")).not.toHaveTextContent("$0.00");
  await fireEvent.mouseEnter(rects[22]!);
  expect(view.container.querySelector("figcaption")).toHaveTextContent(/13:00 · 160 tokens · ≥ \$0\.25, some unknown/);
});

it("renders each model's own entry cost in ModelDrawer instead of the enclosing turn total", async () => {
  const now = Date.UTC(2026, 0, 2, 14);
  const records: UsageRecord[] = [
    {
      id: "mm:0",
      turnId: "mm",
      at: now,
      provider: "claude",
      account: "claude:1",
      environment: "local",
      model: "claude-sonnet-4-5",
      input: 0,
      output: 100,
      cacheRead: 0,
      cacheWrite: 0,
      speed: "standard",
      session: "s1",
      storedCostUsd: 0.3,
      costSource: "provider_reported",
      turnCostUsd: 0.42,
      turnCostSource: "provider_reported",
      turnSplitMismatch: true,
    },
    {
      id: "mm:1",
      turnId: "mm",
      at: now,
      provider: "claude",
      account: "claude:1",
      environment: "local",
      model: "claude-haiku-4-5",
      input: 0,
      output: 1000,
      cacheRead: 0,
      cacheWrite: 0,
      speed: "standard",
      session: "s1",
      storedCostUsd: 0.2,
      costSource: "provider_reported",
      turnCostUsd: 0.42,
      turnCostSource: "provider_reported",
      turnSplitMismatch: true,
    },
  ];
  const rows = modelBreakdown(records);
  const sonnetRow = rows.find((r) => r.model === "claude-sonnet-4-5")!;
  const haikuRow = rows.find((r) => r.model === "claude-haiku-4-5")!;

  const sonnetView = render(ModelDrawer, {
    props: { row: sonnetRow, records, range: "24h", now, onClose: vi.fn() },
  });
  const sonnetRects = screen.getByRole("img", { name: "claude-sonnet-4-5 trend: 24 buckets" }).querySelectorAll("rect");
  await fireEvent.mouseEnter(sonnetRects[23]!);
  expect(sonnetView.container.ownerDocument.querySelector("figcaption")).toHaveTextContent(/14:00 · 100 tokens · \$0\.30/);
  expect(sonnetView.container.ownerDocument.querySelector("figcaption")).not.toHaveTextContent("$0.42");

  cleanup();
  const haikuView = render(ModelDrawer, {
    props: { row: haikuRow, records, range: "24h", now, onClose: vi.fn() },
  });
  const haikuRects = screen.getByRole("img", { name: "claude-haiku-4-5 trend: 24 buckets" }).querySelectorAll("rect");
  await fireEvent.mouseEnter(haikuRects[23]!);
  expect(haikuView.container.ownerDocument.querySelector("figcaption")).toHaveTextContent(/14:00 · 1\.0K tokens · \$0\.20/);
  expect(haikuView.container.ownerDocument.querySelector("figcaption")).not.toHaveTextContent("$0.42");
});
