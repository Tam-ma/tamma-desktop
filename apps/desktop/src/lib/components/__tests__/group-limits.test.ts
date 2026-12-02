import { cleanup, render, screen, within } from "@testing-library/svelte";
import { afterEach, describe, expect, it } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { limitGroups, normalizeQuotaSnapshot, poolLimits } from "../../usage/limits";
import GroupLimits from "../usage/GroupLimits.svelte";

const local = (y: number, mo: number, d: number, h: number, mi: number) => new Date(y, mo - 1, d, h, mi).getTime();
const NOW = local(2026, 12, 1, 9, 0);

const gemini = { name: "Gemini Models", models: ["gemini-4-neon-high", "gemini-4-flash"] };
const other = { name: "Claude and GPT models", models: ["claude-opus-5-5-low"] };

/** An Antigravity account as the hub reports it after `agy usage --json`. */
const snapshot = {
  accounts: [
    {
      instance_id: "antigravity",
      projection: { provider: "antigravity", account: "Antigravity" },
      windows: [
        { id: "agy:gemini-5h", kind: "session", label: "5-hour", used_percent: 100, resets_at_ms: local(2026, 12, 1, 11, 30), window_duration_mins: 300, group: gemini },
        { id: "agy:gemini-weekly", kind: "weekly", label: "Weekly", used_percent: 25, resets_at_ms: local(2026, 12, 7, 9, 0), window_duration_mins: 10080, group: gemini },
        { id: "agy:3p-5h", kind: "session", label: "5-hour", used_percent: 0, resets_at_ms: null, window_duration_mins: 300, group: other },
        { id: "agy:3p-weekly", kind: "weekly", label: "Weekly", used_percent: 40, resets_at_ms: local(2026, 12, 3, 23, 39), window_duration_mins: 10080, group: other },
      ],
    },
  ],
};

afterEach(cleanup);

describe("limits shared by a model group", () => {
  const account = normalizeQuotaSnapshot(snapshot)[0]!;

  it("reads each window's group and the account's models in it", () => {
    const groups = limitGroups(account.windows);
    expect(groups.map((g) => g.name)).toEqual(["Gemini Models", "Claude and GPT models"]);
    expect(groups[0]!.windows.map((w) => w.kind)).toEqual(["session", "weekly"]);
    expect(groups[0]!.windows[0]!.groupModels).toEqual(gemini.models);
  });

  it("shows a 5-hour and a weekly bar per group, with what is left and when it resets", () => {
    render(GroupLimits, { windows: account.windows, now: NOW });
    const sections = screen.getAllByTestId("limit-group");
    expect(sections).toHaveLength(2);

    const g = within(sections[0]!);
    expect(g.getByText("Gemini Models")).toBeInTheDocument();
    const [five, weekly] = g.getAllByTestId("limit-group-window") as [HTMLElement, HTMLElement];
    expect(within(five).getByText("5-hour")).toBeInTheDocument();
    expect(within(five).getByTestId("limit-group-text")).toHaveTextContent("Out until Tue 11:30");
    expect(within(five).getByTestId("limit-group-fill")).toHaveStyle({ width: "0%" });
    expect(within(weekly).getByText("Weekly")).toBeInTheDocument();
    expect(within(weekly).getByTestId("limit-group-text")).toHaveTextContent("75% left · Resets Mon 7 Dec 09:00");
    expect(within(weekly).getByTestId("limit-group-fill")).toHaveStyle({ width: "75%" });
    expect(within(weekly).getByRole("meter")).toHaveAttribute("aria-valuenow", "75");

    // An unused window has no reset pending.
    const o = within(sections[1]!);
    const [unused, used] = o.getAllByTestId("limit-group-window") as [HTMLElement, HTMLElement];
    expect(within(unused).getByTestId("limit-group-text")).toHaveTextContent("100% left · No reset pending");
    expect(within(used).getByTestId("limit-group-text")).toHaveTextContent("60% left · Resets Thu 23:39");
  });

  it("says the same in Arabic", () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    try {
      render(GroupLimits, { windows: account.windows, now: NOW });
      const other = screen.getAllByTestId("limit-group")[1]!;
      const unused = within(other).getAllByTestId("limit-group-window")[0]!;
      expect(within(unused).getByText("5 ساعات")).toBeInTheDocument();
      expect(within(unused).getByTestId("limit-group-text")).toHaveTextContent("المتبقي 100٪ · لا يوجد تجديد منتظر");
    } finally {
      i18n.setExperimental([]);
      i18n.setLocale("en");
    }
  });

  it("pools the group with the most room for the provider's cards", () => {
    const pool = poolLimits([account])[0]!;
    const session = pool.windows.find((w) => w.kind === "session");
    // The Gemini group is out, but the other group's 5-hour window is unused.
    expect(session?.leftPct).toBe(100);
  });
});
