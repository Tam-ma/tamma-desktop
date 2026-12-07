import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import { usage } from "../../stores/usage.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { normalizeTotals, type TotalsResult } from "../../usage/turn-costs";
import { i18n } from "../../i18n/i18n.svelte";
import TurnCostsSection from "./TurnCostsSection.svelte";

afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.useRealTimers(); });

it.each(["resolve", "reject"])("keeps the project totals after an older role query finishes with %s", async outcome => {
  vi.useFakeTimers();
  let resolve!: (v: TotalsResult) => void;
  let reject!: (e: Error) => void;
  const old = new Promise<TotalsResult>((yes, no) => { resolve = yes; reject = no; });
  const totals = normalizeTotals({ total: { turns: 2 }, groups: { project: [
    { key: "docs", turns: 1, estimated_turns: 1, tokens: { input_not_reported: 1 }, equivalent_cost_micros: 500000 },
    { key: "none", turns: 1 },
  ] } });
  daemon.state.projects = [{ id: "docs", name: "Guides", scratch: false, branch: null, pr: null, status: "running",
    currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false }];
  vi.spyOn(usage, "turnTotals").mockReturnValueOnce(old).mockResolvedValueOnce(totals);
  render(TurnCostsSection, { since: 30 });
  await vi.advanceTimersByTimeAsync(0);
  await fireEvent.click(screen.getByRole("tab", { name: "Project" }));
  await vi.advanceTimersByTimeAsync(0);
  if (outcome === "resolve") resolve(normalizeTotals(null)); else reject(new Error("previous query offline"));
  await tick();
  expect(screen.getByText("Guides").closest("tr")).toHaveTextContent("$0.50 ~");
  expect(screen.getByText(i18n.t("turnCosts.none"))).toBeVisible();
  expect(screen.queryByText(i18n.t("turnCosts.unavailable"))).toBeNull();
  expect(screen.queryByTestId("turn-costs-versions")).toBeNull();
});

it("recovers from an unavailable read after switching grouping", async () => {
  vi.useFakeTimers();
  vi.spyOn(usage, "turnTotals").mockRejectedValueOnce(new Error("offline")).mockResolvedValueOnce(normalizeTotals(null));
  render(TurnCostsSection);
  await vi.advanceTimersByTimeAsync(0);
  expect(screen.getByText(i18n.t("turnCosts.unavailable"))).toBeVisible();
  await fireEvent.click(screen.getByRole("tab", { name: "Account" }));
  await vi.advanceTimersByTimeAsync(0);
  expect(screen.getByTestId("turn-costs-empty")).toBeVisible();
});
