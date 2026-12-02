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

  /** An account whose two groups report `[5-hour, weekly]` used shares. */
  const twoGroups = (a: [number, number], o: [number, number]) =>
    normalizeQuotaSnapshot({
      accounts: [
        {
          instance_id: "antigravity",
          projection: { provider: "antigravity", account: "Antigravity" },
          windows: [
            { id: "agy:gemini-5h", kind: "session", used_percent: a[0], resets_at_ms: local(2026, 12, 1, 11, 30), window_duration_mins: 300, group: gemini },
            { id: "agy:gemini-weekly", kind: "weekly", used_percent: a[1], resets_at_ms: local(2026, 12, 7, 9, 0), window_duration_mins: 10080, group: gemini },
            { id: "agy:3p-5h", kind: "session", used_percent: o[0], resets_at_ms: local(2026, 12, 1, 12, 0), window_duration_mins: 300, group: other },
            { id: "agy:3p-weekly", kind: "weekly", used_percent: o[1], resets_at_ms: local(2026, 12, 8, 9, 0), window_duration_mins: 10080, group: other },
          ],
        },
      ],
    });
  const left = (accounts: ReturnType<typeof normalizeQuotaSnapshot>) => {
    const pool = poolLimits(accounts)[0]!;
    return ["session", "weekly"].map((k) => pool.windows.find((w) => w.kind === k)?.leftPct);
  };

  it("takes both of the provider card's windows from the one group the account routes to", () => {
    // Gemini has more 5-hour room, but its weekly window is nearly used up: the account routes
    // to the other group, so both windows come from it.
    expect(left(twoGroups([10, 95], [50, 50]))).toEqual([50, 50]);
  });

  it("shows the account as out when every group is used up", () => {
    // Each group has one window with room, but each is out on the other.
    expect(left(twoGroups([0, 100], [100, 0]))).toEqual([0, 0]);
    expect(left(twoGroups([100, 100], [100, 100]))).toEqual([0, 0]);
  });
});
