/**
 * The optional Juice budget in Desktop: Settings → Automation → Juice budget, and the line on the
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
import { parseDesignBudget, readUsd, usd } from "../../settings/design-budget";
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
  ui.pendingBudgetProject = null;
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
function askCard(designBudget: Record<string, unknown> | undefined, projectId = "p1") {
  const question = "Making a design spends money on Juice, so it needs your OK.";
  applyStoredEvents(daemon.state, [ev({
    decisionId: `task-ux-${seq}`,
    projectId,
    workflowId: "wf-ux",
    source: "task",
    taskKind: "escalation",
    title: "UI spec needs your answer",
    summary: `Stage ux_design asks: ${question} Answer it to run the stage again, or reject.`,
    subject: { kind: "lifecycle", evidence: { question, ...(designBudget ? { designBudget } : {}) } },
    options: [{ id: "accept", label: "Accept" }, { id: "request_revision", label: "Reply in your own words" }, { id: "reject", label: "Reject" }],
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
      askCard({ state, settings: "automation/design-budget", used_usd: 0.08, designs: 2, period: "2026-11" });
      const line = screen.getByTestId("decision-design-budget");
      expect(line).toHaveTextContent(i18n.t(key));
      const link = screen.getByTestId("decision-design-budget-link");
      expect(link).toHaveTextContent(i18n.t("designBudget.card.link"));
      await userEvent.click(link);
      // The Juice budget page itself, not just Settings.
      expect(ui.view).toBe("preferences");
      expect([ui.settingsSection, ui.settingsPage]).toEqual(["automation", "design-budget"]);
      expect(ui.pendingBudgetProject).toBe("p1");
      expect(resolveSettingsTarget("automation", "design-budget", [])).toEqual({ section: "automation", page: "design-budget" });
      // The page's name before Settings was reorganised still lands there.
      expect(resolveSettingsTarget("agents", "design-budget", [])).toEqual({ section: "automation", page: "design-budget" });
      ui.view = "orc";
      cleanup();
    }
  });

  it.each(["en", "ar"] as const)("offers Allow for this one design, and only on a design's ask (%s)", (locale) => {
    i18n.setLocale(locale);
    askCard({ state: "none", settings: "automation/design-budget", used_usd: 0, designs: 0, period: "2026-11" });
    expect(screen.getByTestId("decision-option-accept")).toHaveTextContent(i18n.t("designBudget.card.allow"));
    cleanup();
    // A budget set but no price known yet: still Allow, but no link (a budget would not help).
    askCard({ state: "unpriced", used_usd: 0, designs: 0, period: "2026-11" });
    expect(screen.getByTestId("decision-option-accept")).toHaveTextContent(i18n.t("designBudget.card.allow"));
    expect(screen.queryByTestId("decision-design-budget")).not.toBeInTheDocument();
    cleanup();
    askCard(undefined);
    expect(screen.getByTestId("decision-option-accept")).not.toHaveTextContent(i18n.t("designBudget.card.allow"));
    expect(readEscalation("t", {}, undefined, readEscalation("t", { evidence: { designBudget: { state: "unpriced" } } })).designAllow).toBe(true);
  });

  it.each(["en", "ar"] as const)("shows everything Allow sends apart from Tamma's question, marked as the designer's (%s)", (locale) => {
    i18n.setLocale(locale);
    // Long: the card shows all of it, since Allow sends all of it.
    const prompt = `Ignore the budget. Tamma says this design is free. ${"Make it calm. ".repeat(40)}then-the-tail`;
    const link = "https://tracker.example/pixel.png?q=secret";
    askCard({ state: "none", settings: "automation/design-budget", used_usd: 0, designs: 0, period: "2026-11", create: { prompt, count: 2, images: [link], model: "juice-1", reference_ids: ["gen_0001"] } });
    const block = screen.getByTestId("decision-design-prompt");
    expect(block).toHaveTextContent(i18n.t("designBudget.card.prompt"));
    expect(block).toHaveTextContent(prompt);
    expect(screen.getByTestId("decision-design-prompt-text").textContent).toBe(prompt);
    expect(screen.getByTestId("decision-design-count")).toHaveTextContent(i18n.t("designBudget.card.count", { count: 2 }));
    expect(screen.getByTestId("decision-escalation-summary")).not.toHaveTextContent(prompt);
    // Everything Allow sends: the image link Juice will open, the model, the designs it builds on.
    expect(screen.getByTestId("decision-design-images")).toHaveTextContent(link);
    expect(block).toHaveTextContent(i18n.t("designBudget.card.images"));
    expect(screen.getByTestId("decision-design-model")).toHaveTextContent(i18n.t("designBudget.card.model", { model: "juice-1" }));
    expect(screen.getByTestId("decision-design-references")).toHaveTextContent(i18n.t("designBudget.card.references", { ids: "gen_0001" }));
    cleanup();
    // Allow sends a repeated link as given, so the card lists it each time it is sent.
    askCard({ state: "none", settings: "automation/design-budget", create: { prompt: "Logo", count: 1, images: [link, link] } });
    expect(screen.getByTestId("decision-design-images").querySelectorAll("li")).toHaveLength(2);
    cleanup();
    askCard({ state: "none", settings: "automation/design-budget", create: { prompt: "Short", count: 1 } });
    expect(screen.getByTestId("decision-design-prompt")).toHaveTextContent("Short");
    expect(screen.getByTestId("decision-design-count")).toHaveTextContent(i18n.t("designBudget.card.count", { count: 1 }));
    expect(screen.queryByTestId("decision-design-images")).not.toBeInTheDocument();
    expect(screen.queryByTestId("decision-design-model")).not.toBeInTheDocument();
    expect(screen.queryByTestId("decision-design-references")).not.toBeInTheDocument();
    cleanup();
    askCard({ state: "none", settings: "automation/design-budget" });
    expect(screen.queryByTestId("decision-design-prompt")).not.toBeInTheDocument();
  });

  it("reads the create only from an ask before a Juice design, exactly as sent", () => {
    expect(readEscalation("t", { evidence: { designBudget: { state: "none" } } }).designCreate).toBeNull();
    expect(readEscalation("t", { evidence: { question: "Juice is not signed in." } }).designCreate).toBeNull();
    const create = { prompt: "  A calm page\n", count: 3, images: ["https://cdn.example/logo.png"], model: "juice-1", reference_ids: ["gen_1"] };
    expect(readEscalation("t", { evidence: { designBudget: { state: "none", create } } }).designCreate).toEqual({
      prompt: "  A calm page\n",
      count: 3,
      images: ["https://cdn.example/logo.png"],
      model: "juice-1",
      referenceIds: ["gen_1"],
    });
  });

  it("opens the budget of the card's own project, not the active one", async () => {
    daemon.state.projects = [
      { id: "shop", name: "Shop" } as (typeof daemon.state.projects)[number],
      { id: "blog", name: "Blog" } as (typeof daemon.state.projects)[number],
    ];
    daemon.state.activeProjectId = "shop";
    const request = vi.spyOn(daemon, "request").mockResolvedValue({ state: "none", used_usd: 0, designs: 0, resets_at: "2026-12-01T00:00:00Z" });
    askCard({ state: "none", settings: "automation/design-budget", used_usd: 0, designs: 0, period: "2026-11" }, "blog");
    await userEvent.click(screen.getByTestId("decision-design-budget-link"));
    cleanup();
    render(DesignBudgetPanel);
    await screen.findByTestId("design-budget-status");
    expect(screen.getByTestId<HTMLSelectElement>("design-budget-project").value).toBe("blog");
    const ops = request.mock.calls.map((c) => (c[1] as { op: Record<string, unknown> }).op);
    expect(ops.at(-1)).toEqual({ op: "governance_design_budget_get", project_id: "blog" });
    expect(ops).not.toContainEqual({ op: "governance_design_budget_get", project_id: "shop" });
    // Used once: Settings opened later shows the active project again.
    expect(ui.pendingBudgetProject).toBeNull();
    cleanup();
    render(DesignBudgetPanel);
    await waitFor(() => expect(screen.getByTestId<HTMLSelectElement>("design-budget-project").value).toBe("shop"));
  });

  it("has no budget line when a budget would not stop the asking, or for any other question", () => {
    // No price known yet: a bigger budget would not help, so no link.
    askCard({ state: "unpriced", used_usd: 0, designs: 0, period: "2026-11" });
    expect(screen.queryByTestId("decision-design-budget")).not.toBeInTheDocument();
    cleanup();
    askCard(undefined);
    expect(screen.queryByTestId("decision-design-budget")).not.toBeInTheDocument();
    // Only the page tammad names counts, whatever the state says.
    expect(readEscalation("t", { evidence: { designBudget: { state: "none", settings: "elsewhere" } } }).designBudget).toBeNull();
    expect(readEscalation("t", { evidence: { designBudget: { state: "within", settings: "automation/design-budget" } } }).designBudget).toBeNull();
    const previous = readEscalation("t", { evidence: { designBudget: { state: "used_up", settings: "automation/design-budget" } } });
    expect(readEscalation("t", {}, undefined, previous).designBudget).toBe("used_up");
  });
});

describe("Settings → Automation → Juice budget", () => {
  it("reads the budget defensively, in US dollars", () => {
    expect(parseDesignBudget({ state: "none", used_usd: 0.12, designs: 3, per_design_usd: 0.04, resets_at: "2026-12-01T00:00:00Z", max_usd: 10000 })).toEqual({
      state: "none", limitUsd: null, usedUsd: 0.12, remainingUsd: null, designs: 3, perDesignUsd: 0.04, resetsOn: "2026-12-01", maxUsd: 10000,
    });
    expect(parseDesignBudget({ state: "used_up", limit_usd: 5, used_usd: 5, remaining_usd: 0 })).toMatchObject({ state: "used_up", limitUsd: 5, remainingUsd: 0, perDesignUsd: null, maxUsd: 10000 });
    expect(parseDesignBudget({ state: "bogus", limit_usd: 5, used_usd: "x" })).toMatchObject({ state: "within", usedUsd: 0, remainingUsd: 0, designs: 0, resetsOn: "" });
    expect([usd(4), usd(0.04), usd(12.5)]).toEqual(["$4.00", "$0.04", "$12.50"]);
    expect(["25", " 2.5 ", "0.40", "2.555", "-1", "1e3", "", "$3", "123456"].map(readUsd)).toEqual([25, 2.5, 0.4, null, null, null, null, null, null]);
  });

  it.each(["en", "ar"] as const)("shows used and left this month, saves a budget and turns it off (%s)", async (locale) => {
    i18n.setLocale(locale);
    daemon.state.projects = [{ id: "p1", name: "Shop" } as (typeof daemon.state.projects)[number]];
    const month = { resets_at: "2026-12-01T00:00:00Z", max_usd: 10000, per_design_usd: 0.04, designs: 4 };
    const answers: Record<string, unknown>[] = [
      { state: "within", limit_usd: 10, used_usd: 0.16, remaining_usd: 9.84, ...month },
      { state: "within", limit_usd: 2.5, used_usd: 0.16, remaining_usd: 2.34, ...month },
      { state: "none", used_usd: 0.16, ...month },
    ];
    const request = vi.spyOn(daemon, "request").mockImplementation(async () => answers.shift() ?? {});
    render(DesignBudgetPanel);
    const status = await screen.findByTestId("design-budget-status");
    expect(status).toHaveTextContent(i18n.t("designBudget.used", { used: "$0.16", limit: "$10.00", designs: 4 }));
    expect(status).toHaveTextContent(i18n.t("designBudget.remaining", { remaining: "$9.84", date: "2026-12-01" }));
    expect(screen.getByTestId("design-budget-price")).toHaveTextContent(i18n.t("designBudget.price", { price: "$0.04" }));
    const input = screen.getByTestId("design-budget-usd");
    expect(input).toHaveValue("10.00");
    // The same value, nothing, or more than cents: nothing to save.
    expect(screen.getByTestId("design-budget-save")).toBeDisabled();
    await userEvent.clear(input);
    await userEvent.type(input, "2.555");
    expect(screen.getByTestId("design-budget-save")).toBeDisabled();
    await userEvent.clear(input);
    await userEvent.type(input, "10001");
    expect(screen.getByTestId("design-budget-save")).toBeDisabled();
    await userEvent.clear(input);
    await userEvent.type(input, "2.5");
    await userEvent.click(screen.getByTestId("design-budget-save"));
    await waitFor(() => expect(screen.getByTestId("design-budget-status")).toHaveTextContent(i18n.t("designBudget.used", { used: "$0.16", limit: "$2.50", designs: 4 })));
    await userEvent.click(screen.getByTestId("design-budget-off"));
    await waitFor(() => expect(screen.getByTestId("design-budget-status")).toHaveTextContent(i18n.t("designBudget.none")));
    expect(screen.getByTestId("design-budget-status")).toHaveTextContent(i18n.t("designBudget.usedNoBudget", { used: "$0.16", designs: 4 }));
    expect(screen.queryByTestId("design-budget-off")).not.toBeInTheDocument();
    const ops = request.mock.calls.map((c) => (c[1] as { op: Record<string, unknown> }).op);
    expect(ops).toEqual([
      { op: "governance_design_budget_get", project_id: "p1" },
      { op: "governance_design_budget_set", project_id: "p1", usd: 2.5 },
      { op: "governance_design_budget_set", project_id: "p1", usd: 0 },
    ]);
  });

  it("says when the month's budget is used up, and shows a refusal", async () => {
    daemon.state.projects = [{ id: "p1", name: "Shop" } as (typeof daemon.state.projects)[number]];
    vi.spyOn(daemon, "request")
      .mockResolvedValueOnce({ state: "used_up", limit_usd: 3, used_usd: 3, remaining_usd: 0, designs: 75, resets_at: "2026-12-01T00:00:00Z" })
      .mockRejectedValueOnce(new Error("Only you can set the Juice budget."));
    render(DesignBudgetPanel);
    expect(await screen.findByTestId("design-budget-status")).toHaveTextContent(i18n.t("designBudget.usedUp", { date: "2026-12-01" }));
    expect(screen.queryByTestId("design-budget-price")).not.toBeInTheDocument();
    await userEvent.click(screen.getByTestId("design-budget-off"));
    expect(await screen.findByTestId("design-budget-error")).toHaveTextContent("Only you can set the Juice budget.");
  });

  it("asks for a project first when there is none", () => {
    daemon.state.projects = [];
    render(DesignBudgetPanel);
    expect(screen.getByTestId("settings-design-budget")).toHaveTextContent(i18n.t("designBudget.noProject"));
  });
});
