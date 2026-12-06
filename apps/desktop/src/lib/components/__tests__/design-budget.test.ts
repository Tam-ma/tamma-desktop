/**
 * The optional Juice budget in Desktop: Settings → Agents → Juice budget, and the line on the
 * card Tamma shows when it asks before a design. With no budget, or with this month's used
 * up, the card links straight to the budget setting. A design inside the budget makes no card
 * at all (tammad does not ask; pinned in tamma-workflows `tests/design_budget.rs`).
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { StoredEvent } from "../../ipc/types";
import { readEscalation } from "../../lawh/escalation";
import { parseDesignBudget } from "../../settings/design-budget";
import { resolveSettingsTarget } from "../../settings/pages";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";
import DesignBudgetPanel from "../settings/DesignBudgetPanel.svelte";

afterEach(() => {
  cleanup();
  Object.assign(daemon.state, initialDaemonState());
  ui.view = "orc";
  i18n.setLocale("en");
  vi.restoreAllMocks();
});

let seq = 0;
function ev(payload: Record<string, unknown>): StoredEvent {
  seq += 1;
  return {
    seq: String(seq),
    event_id: `ev-${seq}`,
    type: "LAWH.DECISION.PUBLISHED",
    schema_version: 1,
    recorded_at: "2026-11-30T10:00:00Z",
    correlation_id: "wf-ux",
    payload,
    tags: [],
  };
}

/** The design step's ask, as tammad publishes it, carrying the budget facts it sent. */
function askCard(designBudget: Record<string, unknown> | undefined) {
  const question = "Making a design spends Juice credits, so it needs your OK.";
  applyStoredEvents(daemon.state, [ev({
    decisionId: `task-ux-${seq}`,
    projectId: "p1",
    workflowId: "wf-ux",
    source: "task",
    taskKind: "escalation",
    title: "UI spec needs your answer",
    summary: `Stage ux_design asks: ${question} Answer it to run the stage again, or reject.`,
    subject: { kind: "lifecycle", evidence: { question, ...(designBudget ? { designBudget } : {}) } },
    options: [{ id: "request_revision", label: "Request revision" }, { id: "reject", label: "Reject" }],
  })], false, []);
  return render(DecisionCard, { props: { decision: daemon.state.decisions.at(-1)! } });
}

describe("the ask before a Juice design", () => {
  it.each([
    ["none", "designBudget.card.none"],
    ["used_up", "designBudget.card.usedUp"],
  ] as const)("with the budget %s, the card says so and links to the budget setting itself", async (state, key) => {
    for (const locale of ["en", "ar"] as const) {
      i18n.setLocale(locale);
      askCard({ state, settings: "agents/design-budget", used: 2, period: "2026-11" });
      const line = screen.getByTestId("decision-design-budget");
      expect(line).toHaveTextContent(i18n.t(key));
      const link = screen.getByTestId("decision-design-budget-link");
      expect(link).toHaveTextContent(i18n.t("designBudget.card.link"));
      await userEvent.click(link);
      // The Juice budget page itself, not just Settings.
      expect(ui.view).toBe("preferences");
      expect([ui.settingsSection, ui.settingsPage]).toEqual(["agents", "design-budget"]);
      expect(resolveSettingsTarget("agents", "design-budget", [])).toEqual({ section: "agents", page: "design-budget" });
      ui.view = "orc";
      cleanup();
    }
  });

  it("has no budget line when a budget would not stop the asking, or for any other question", () => {
    // A person's own always-ask rule: setting a budget would not help, so no link.
    askCard({ state: "managed", used: 0, period: "2026-11" });
    expect(screen.queryByTestId("decision-design-budget")).not.toBeInTheDocument();
    cleanup();
    askCard(undefined);
    expect(screen.queryByTestId("decision-design-budget")).not.toBeInTheDocument();
    // Only the page tammad names counts, whatever the state says.
    expect(readEscalation("t", { evidence: { designBudget: { state: "none", settings: "elsewhere" } } }).designBudget).toBeNull();
    expect(readEscalation("t", { evidence: { designBudget: { state: "within", settings: "agents/design-budget" } } }).designBudget).toBeNull();
    const previous = readEscalation("t", { evidence: { designBudget: { state: "used_up", settings: "agents/design-budget" } } });
    expect(readEscalation("t", {}, undefined, previous).designBudget).toBe("used_up");
  });
});

describe("Settings → Agents → Juice budget", () => {
  it("reads the budget defensively", () => {
    expect(parseDesignBudget({ state: "none", used: 3, resets_at: "2026-12-01T00:00:00Z", max_credits: 100000 })).toEqual({
      state: "none", credits: null, used: 3, remaining: null, resetsOn: "2026-12-01", maxCredits: 100000,
    });
    expect(parseDesignBudget({ state: "used_up", credits: 5, used: 5, remaining: 0 })).toMatchObject({ state: "used_up", credits: 5, remaining: 0, maxCredits: 100000 });
    expect(parseDesignBudget({ state: "bogus", credits: 5, used: "x" })).toMatchObject({ state: "within", used: 0, remaining: 0, resetsOn: "" });
  });

  it.each(["en", "ar"] as const)("shows used and left this month, saves a budget and turns it off (%s)", async (locale) => {
    i18n.setLocale(locale);
    daemon.state.projects = [{ id: "p1", name: "Shop" } as (typeof daemon.state.projects)[number]];
    const answers: Record<string, unknown>[] = [
      { state: "within", credits: 10, used: 4, remaining: 6, resets_at: "2026-12-01T00:00:00Z", max_credits: 100000 },
      { state: "within", credits: 25, used: 4, remaining: 21, resets_at: "2026-12-01T00:00:00Z", max_credits: 100000 },
      { state: "none", used: 4, resets_at: "2026-12-01T00:00:00Z", max_credits: 100000 },
    ];
    const request = vi.spyOn(daemon, "request").mockImplementation(async () => answers.shift() ?? {});
    render(DesignBudgetPanel);
    const status = await screen.findByTestId("design-budget-status");
    expect(status).toHaveTextContent(i18n.t("designBudget.used", { used: 4, credits: 10 }));
    expect(status).toHaveTextContent(i18n.t("designBudget.remaining", { remaining: 6, date: "2026-12-01" }));
    const input = screen.getByTestId("design-budget-credits");
    // The same value, nothing, or not a whole number: nothing to save.
    expect(screen.getByTestId("design-budget-save")).toBeDisabled();
    await userEvent.clear(input);
    await userEvent.type(input, "2.5");
    expect(screen.getByTestId("design-budget-save")).toBeDisabled();
    await userEvent.clear(input);
    await userEvent.type(input, "25");
    await userEvent.click(screen.getByTestId("design-budget-save"));
    await waitFor(() => expect(screen.getByTestId("design-budget-status")).toHaveTextContent(i18n.t("designBudget.used", { used: 4, credits: 25 })));
    await userEvent.click(screen.getByTestId("design-budget-off"));
    await waitFor(() => expect(screen.getByTestId("design-budget-status")).toHaveTextContent(i18n.t("designBudget.none")));
    expect(screen.getByTestId("design-budget-status")).toHaveTextContent(i18n.t("designBudget.usedNoBudget", { used: 4 }));
    expect(screen.queryByTestId("design-budget-off")).not.toBeInTheDocument();
    const ops = request.mock.calls.map((c) => (c[1] as { op: Record<string, unknown> }).op);
    expect(ops).toEqual([
      { op: "governance_design_budget_get", project_id: "p1" },
      { op: "governance_design_budget_set", project_id: "p1", credits: 25 },
      { op: "governance_design_budget_set", project_id: "p1", credits: 0 },
    ]);
  });

  it("says when the month's budget is used up, and shows a refusal", async () => {
    daemon.state.projects = [{ id: "p1", name: "Shop" } as (typeof daemon.state.projects)[number]];
    vi.spyOn(daemon, "request")
      .mockResolvedValueOnce({ state: "used_up", credits: 3, used: 3, remaining: 0, resets_at: "2026-12-01T00:00:00Z" })
      .mockRejectedValueOnce(new Error("Only you can set the Juice budget."));
    render(DesignBudgetPanel);
    expect(await screen.findByTestId("design-budget-status")).toHaveTextContent(i18n.t("designBudget.usedUp", { date: "2026-12-01" }));
    await userEvent.click(screen.getByTestId("design-budget-off"));
    expect(await screen.findByTestId("design-budget-error")).toHaveTextContent("Only you can set the Juice budget.");
  });

  it("asks for a project first when there is none", () => {
    daemon.state.projects = [];
    render(DesignBudgetPanel);
    expect(screen.getByTestId("settings-design-budget")).toHaveTextContent(i18n.t("designBudget.noProject"));
  });
});
