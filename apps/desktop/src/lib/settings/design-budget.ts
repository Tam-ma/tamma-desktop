/**
 * Settings → Agents → Juice budget: how many Juice credits a project's designer may spend in
 * one calendar month (UTC) without asking. With no budget every design asks; once the budget
 * is used up Tamma asks again. Sharing a design always asks. Only the person sets it.
 */
import { n, nOrNull, obj, s } from "../ipc/daemon-ops";

export interface DesignBudget {
  state: "none" | "within" | "used_up";
  /** Credits per month, or null when no budget is set. */
  credits: number | null;
  used: number;
  remaining: number | null;
  /** When the month starts again, `YYYY-MM-DD` (UTC). */
  resetsOn: string;
  maxCredits: number;
}

/** Reads `governance.design_budget.get` / `set` defensively. */
export function parseDesignBudget(raw: unknown): DesignBudget {
  const v = obj(raw);
  const credits = nOrNull(v["credits"]);
  const state = credits === null ? "none" : v["state"] === "used_up" ? "used_up" : "within";
  return {
    state,
    credits,
    used: n(v["used"]),
    remaining: credits === null ? null : n(v["remaining"]),
    resetsOn: s(v["resets_at"]).slice(0, 10),
    maxCredits: n(v["max_credits"], 100_000),
  };
}
