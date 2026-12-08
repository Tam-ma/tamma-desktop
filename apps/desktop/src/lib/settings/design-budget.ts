/**
 * Settings → Automation → Juice budget: how many US dollars a project's designer may spend on Juice
 * designs in one calendar month (UTC) without asking. With no budget every design asks; once
 * the budget is used up Tamma asks again. Sharing a design always asks. Only the person sets it.
 */
import { n, nOrNull, obj, s } from "../ipc/daemon-ops";

export interface DesignBudget {
  state: "none" | "within" | "used_up";
  /** US dollars per month, or null when no budget is set. */
  limitUsd: number | null;
  usedUsd: number;
  remainingUsd: number | null;
  /** Designs made this month (a create of `count` 3 is 3). */
  designs: number;
  /** What one design costs, as Juice last said or Tamma measured; null until known. */
  perDesignUsd: number | null;
  /** When the month starts again, `YYYY-MM-DD` (UTC). */
  resetsOn: string;
  maxUsd: number;
}

/** Reads `governance.design_budget.get` / `set` defensively. */
export function parseDesignBudget(raw: unknown): DesignBudget {
  const v = obj(raw);
  const limitUsd = nOrNull(v["limit_usd"]);
  const state = limitUsd === null ? "none" : v["state"] === "used_up" ? "used_up" : "within";
  return {
    state,
    limitUsd,
    usedUsd: n(v["used_usd"]),
    remainingUsd: limitUsd === null ? null : n(v["remaining_usd"]),
    designs: n(v["designs"]),
    perDesignUsd: nOrNull(v["per_design_usd"]),
    resetsOn: s(v["resets_at"]).slice(0, 10),
    maxUsd: n(v["max_usd"], 10_000),
  };
}

/** A dollar amount as the budget page shows it: `$4.00`, `$0.04`, `$12.50`. */
export function usd(value: number): string {
  return `$${value.toFixed(2)}`;
}

/** What the person typed, as dollars and cents (`25`, `2.5`, `0.40`), or null. */
export function readUsd(text: string): number | null {
  const t = text.trim();
  return /^\d{1,5}(\.\d{1,2})?$/.test(t) ? Number(t) : null;
}
