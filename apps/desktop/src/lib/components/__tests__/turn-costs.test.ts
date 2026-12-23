/**
 * Per-turn usage and API-equivalent cost: the run summary beside the stamp,
 * the Usage page breakdown, "not reported" kept apart from 0, Tamma's own
 * turns labelled "Tamma", and plan renewal / lapsed sign-in on the limits.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { RunCompletionItem } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { normalizeQuotaSnapshot } from "../../usage/limits";
import { fmtTotalsCost, hasUnreported, normalizeTotals, reportedTokens, roleLabel } from "../../usage/turn-costs";
import RunCompletionCard from "../canvas/RunCompletionCard.svelte";
import TurnCostsSection from "../usage/TurnCostsSection.svelte";

const row = (key: string, turns: number, micros: number, extra: Record<string, unknown> = {}) => ({
  key,
  turns,
  tokens: { input: 1_000 * turns, output: 100 * turns, cache_read: 0, cache_write: 0, reasoning: 0, input_not_reported: 0, output_not_reported: 0, ...extra },
  equivalent_cost_micros: micros,
  list_price_turns: turns,
  estimated_turns: 0,
  not_reported_turns: 0,
  price_table_versions: ["2026-12-01.1"],
});

const totals = {
  price_table_version: "2026-12-01.1",
  total: row("total", 3, 4_500_000),
  groups: {
    role: [row("orchestrator", 1, 500_000), row("implementer", 2, 4_000_000)],
    account: [row("claude-work", 3, 4_500_000)],
  },
};

const completion: RunCompletionItem = {
  kind: "completion",
  id: "c1",
  workflowId: "wf-42",
  projectId: "p1",
  verdict: "all_done",
  checks: [],
  askedItems: [],
  summary: "All done",
  nextStep: null,
  at: 0,
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("turn cost totals model", () => {
  it("keeps not-reported apart from zero and names Tamma's own turns Tamma", () => {
    const t = normalizeTotals({
      total: { ...row("total", 2, 10), tokens: { input: 50, input_not_reported: 1, output_not_reported: 1 } },
      groups: { role: [row("orchestrator", 1, 10)] },
    });
    expect(t.total.input).toBe(50);
    expect(t.total.inputNotReported).toBe(1);
    expect(hasUnreported(t.total)).toBe(true);
    expect(reportedTokens(t.total)).toBe(50);
    const tr = (k: Parameters<typeof i18n.t>[0]) => i18n.t(k);
    expect(roleLabel("orchestrator", tr)).toBe("Tamma");
    expect(roleLabel("orc", tr)).toBe("Tamma");
    expect(roleLabel("ux_designer", tr)).toBe("Interface designer");
    expect(roleLabel("security-reviewer", tr)).toBe("Security reviewer");
    expect(normalizeTotals(null).total.turns).toBe(0);
  });
});

describe("run summary beside the stamp", () => {
  it("shows the run's tokens, cost and per-role split with Tamma's turns counted", async () => {
    const req = vi.spyOn(daemon, "request").mockResolvedValue(totals as never);
    render(RunCompletionCard, { props: { completion } });
    const summary = await screen.findByTestId("run-cost-summary");
    expect(req).toHaveBeenCalledWith("daemon_call", { op: { op: "usage_totals", run_id: "wf-42", group_by: ["role"] } });
    expect(summary.textContent).toContain("$4.50");
    expect(summary.textContent).toContain("3 turns");
    const roles = screen.getByTestId("run-cost-roles");
    expect(roles.textContent).toContain("Tamma · $0.50");
    expect(roles.textContent).toContain("Developer · $4.00");
    expect(document.body.textContent ?? "").not.toMatch(/orchestrat/i);
    expect(screen.getByTestId("tam-stamp")).toBeTruthy();
  });

  it("says when some turns did not report usage", async () => {
    vi.spyOn(daemon, "request").mockResolvedValue({
      ...totals,
      total: row("total", 3, 4_500_000, { input_not_reported: 1 }),
    } as never);
    render(RunCompletionCard, { props: { completion } });
    expect(await screen.findByTestId("run-cost-unreported")).toBeTruthy();
  });

  it("shows a turn whose session totals were lost as cost unknown, never $0.00", async () => {
    const lost = { ...row("developer", 1, 0, { input: 0, output: 0 }), list_price_turns: 0, estimated_turns: 1, cost_known_turns: 0, session_baseline_unknown_turns: 1 };
    vi.spyOn(daemon, "request").mockResolvedValue({ ...totals, total: { ...lost, key: "total" }, groups: { role: [lost] } } as never);
    render(RunCompletionCard, { props: { completion } });
    const summary = await screen.findByTestId("run-cost-summary");
    expect(summary.textContent).toContain("cost unknown");
    expect(summary.textContent).not.toContain("$0.00");
    expect(screen.getByTestId("run-cost-roles").textContent).toContain("Developer · unknown");
    expect(screen.getByTestId("run-cost-session-unknown").textContent).toBe(i18n.t("runCost.sessionUnknown"));
    cleanup();
    // Beside a turn with a known cost, the total says part of it is unknown.
    const mixed = { ...row("total", 2, 646_595), cost_known_turns: 1, session_baseline_unknown_turns: 1 };
    vi.spyOn(daemon, "request").mockResolvedValue({ ...totals, total: mixed } as never);
    render(RunCompletionCard, { props: { completion } });
    const partial = (await screen.findByTestId("run-cost-summary")).textContent ?? "";
    expect(partial).toContain("at least $0.65 at API prices, some unknown");
    expect(partial).not.toContain("about");
    cleanup();
    render(TurnCostsSection, { props: { since: null } });
    expect((await screen.findByTestId("turn-costs-total")).textContent).toContain("≥ $0.65, some unknown");
    expect(screen.getByTestId("turn-costs-session-unknown")).toBeTruthy();
  });

  it("says when a turn's cost holds an interrupted turn's spend or comes from a new session", async () => {
    const noted = { ...row("total", 2, 400_000), estimated_turns: 1, includes_interrupted_turns: 1, session_changed_turns: 1 };
    vi.spyOn(daemon, "request").mockResolvedValue({ ...totals, total: noted } as never);
    render(RunCompletionCard, { props: { completion } });
    expect((await screen.findByTestId("run-cost-includes-interrupted")).textContent).toBe(i18n.t("runCost.includesInterrupted"));
    expect(screen.getByTestId("run-cost-session-changed").textContent).toBe(i18n.t("runCost.sessionChanged"));
    cleanup();
    render(TurnCostsSection, { props: { since: null } });
    expect(await screen.findByTestId("turn-costs-includes-interrupted")).toBeTruthy();
    expect(screen.getByTestId("turn-costs-session-changed")).toBeTruthy();
  });

  it("words an unknown cost in the reader's language", () => {
    const lost = normalizeTotals({ total: { ...row("total", 1, 0), cost_known_turns: 0 } }).total;
    const partial = normalizeTotals({ total: { ...row("total", 2, 650_000), cost_known_turns: 1 } }).total;
    expect(fmtTotalsCost(lost)).toBe("unknown");
    i18n.setExperimental(["arabic"]);
    try {
      i18n.setLocale("ar");
      expect(fmtTotalsCost(lost)).toBe(i18n.t("costTotal.unknown"));
      expect(fmtTotalsCost(lost)).not.toBe("unknown");
      expect(fmtTotalsCost(partial)).toBe(i18n.t("costTotal.someUnknown", { cost: "$0.65" }));
    } finally {
      i18n.setExperimental([]);
      i18n.setLocale("en");
    }
  });

  it("stays quiet when totals cannot be read", async () => {
    vi.spyOn(daemon, "request").mockRejectedValue(new Error("offline"));
    render(RunCompletionCard, { props: { completion } });
    await waitFor(() => expect(screen.queryByTestId("run-cost")).toBeNull());
    expect(screen.getByTestId("completion-summary").textContent).toBe("All done");
  });
});

describe("models without a published price", () => {
  it("leaves them out of the cost and names them", async () => {
    const unpriced = { ...row("total", 2, 0), price_unknown_turns: 2, unpriced_models: ["gemini-4-neon", "gpt-6.2-astra"] };
    vi.spyOn(daemon, "request").mockResolvedValue({ ...totals, total: unpriced } as never);
    render(TurnCostsSection, { props: { since: null } });
    const note = await screen.findByTestId("turn-costs-unpriced");
    expect(note.textContent).toContain("gemini-4-neon, gpt-6.2-astra");
    cleanup();
    render(RunCompletionCard, { props: { completion } });
    expect(await screen.findByTestId("run-cost-unpriced")).toBeTruthy();
  });

  it("renders unknown (never $0.00) for a known model with no reported tokens or cost", async () => {
    const knownNoTokens = {
      ...row("claude-sonnet-4-5", 1, 0, { input: 0, output: 0, input_not_reported: 1, output_not_reported: 1 }),
      list_price_turns: 0,
      not_reported_turns: 1,
      price_unknown_turns: 0,
      incomplete_pricing_turns: 0,
      cost_known_turns: 0,
    };
    const partialKnown = {
      ...row("claude-haiku-4-5", 2, 500_000, { input: 1_000, output: 100, input_not_reported: 1, output_not_reported: 1 }),
      list_price_turns: 1,
      not_reported_turns: 1,
      price_unknown_turns: 0,
      incomplete_pricing_turns: 0,
      cost_known_turns: 1,
    };
    vi.spyOn(daemon, "request").mockResolvedValue({
      price_table_version: "2026-12-01.1",
      total: knownNoTokens,
      groups: {
        role: [knownNoTokens, partialKnown],
      },
    } as never);
    render(TurnCostsSection, { props: { since: null } });
    const totalEl = await screen.findByTestId("turn-costs-total");
    expect(totalEl.textContent).toContain("unknown");
    expect(totalEl.textContent).not.toContain("$0.00");
    const rows = screen.getAllByTestId("turn-costs-row");
    const noTokRow = rows.find((r) => r.getAttribute("data-key") === "claude-sonnet-4-5")!;
    expect(noTokRow.textContent).toContain("unknown");
    expect(noTokRow.textContent).not.toContain("$0.00");
    const partialRow = rows.find((r) => r.getAttribute("data-key") === "claude-haiku-4-5")!;
    expect(partialRow.textContent).toContain("≥ $0.50, some unknown");
  });
});

describe("Usage page breakdown", () => {
  it("groups every turn by role and account", async () => {
    const req = vi.spyOn(daemon, "request").mockResolvedValue(totals as never);
    render(TurnCostsSection, { props: { since: null } });
    await waitFor(() => expect(screen.getAllByTestId("turn-costs-row")).toHaveLength(2));
    // Only the shown grouping is queried.
    expect(req).toHaveBeenCalledWith("daemon_call", { op: { op: "usage_totals", group_by: ["role"] } });
    const byRole = screen.getAllByTestId("turn-costs-row").map((r) => r.textContent ?? "");
    expect(byRole[0]).toContain("Developer"); // most expensive first
    expect(byRole[1]).toContain("Tamma");
    await userEvent.click(screen.getByRole("tab", { name: "Account" }));
    const rows = screen.getAllByTestId("turn-costs-row");
    expect(rows).toHaveLength(1);
    expect(rows[0]!.textContent).toContain("claude-work");
    expect(rows[0]!.textContent).toContain("$4.50");
    expect(screen.getByText("Prices from table 2026-12-01.1")).toBeTruthy();
  });
});

describe("plan renewal and lapsed sign-in", () => {
  it("reads renewal dates and the lapsed-token stale reason", () => {
    const [a] = normalizeQuotaSnapshot({
      accounts: [
        {
          instance_id: "kimi-1",
          stale: true,
          stale_reason: "sign_in_lapsed",
          renewal: { at_ms: 1_800_000_000_000, kind: "renews", source: "reported" },
          windows: [{ id: "limit_7d", kind: "weekly", used_percent: 40 }],
          unavailable: { reason: "probe_failed", message: "sign-in token lapsed" },
        },
      ],
    });
    expect(a!.stale).toBe(true);
    expect(a!.staleReason).toBe("sign_in_lapsed");
    expect(a!.renewal).toEqual({ at: 1_800_000_000_000, kind: "renews", estimated: false });
    expect(a!.windows[0]!.usedPct).toBe(40);
  });
});
