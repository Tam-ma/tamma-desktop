/**
 * The status bar's provider health: one row per account with its exact issue, and the count
 * of accounts that cannot take work now. "Nearly used up" is shown but is not an issue (the
 * account still runs); an account the person turned off is listed as off and not counted.
 */
import { formatAccountDisplayName } from "../stores/projection";
import type { LimitAccount } from "./limits";

export type HealthKind = "ok" | "near" | "out" | "sign_in" | "unreachable" | "cannot_run" | "off";

export interface HealthRow {
  id: string;
  name: string;
  kind: HealthKind;
  /** When an `out` (or `near`) account's limit resets, when known. */
  resetsAt: number | null;
  /** The account the work runs on now. */
  inUse: boolean;
}

/** Kinds that keep an account from taking work: what the status bar counts. */
export const ISSUE_KINDS: ReadonlySet<HealthKind> = new Set(["out", "sign_in", "unreachable", "cannot_run"]);

/** Issues first (most actionable first), then nearly used up, ready, off; by name within. */
const ORDER: Record<HealthKind, number> = { sign_in: 0, out: 1, unreachable: 2, cannot_run: 3, near: 4, ok: 5, off: 6 };

const SIGN_IN_CODES = new Set(["agy_sign_in_unconfirmed"]);

export function healthKind(a: LimitAccount): HealthKind {
  // Turned off by the person: not an issue, whatever it last said (as the Orchestrator sees it).
  if (a.enabled === false) return "off";
  if (a.reason === "auth_required" || (a.code && SIGN_IN_CODES.has(a.code))) return "sign_in";
  if (a.reason === "cannot_run" || a.status === "cannot_run") return "cannot_run";
  if (a.status === "exhausted" || a.limit?.state === "out") return "out";
  if (a.status === "cooldown") return "unreachable";
  // Checks stopped for another reason than sign-in (the service says that one as a reason).
  if (a.checkEnabled === false) return "off";
  if (a.limit?.state === "near") return "near";
  return "ok";
}

export function healthRows(accounts: readonly LimitAccount[]): HealthRow[] {
  return accounts
    .filter((a) => a.status !== "removed")
    .map((a): HealthRow => {
      const kind = healthKind(a);
      return {
        id: a.id,
        name: formatAccountDisplayName(a.provider, a.label) || a.id,
        kind,
        resetsAt: kind === "out" || kind === "near" ? (a.limit?.resetsAt ?? null) : null,
        inUse: a.status === "active",
      };
    })
    .sort((x, y) => ORDER[x.kind] - ORDER[y.kind] || x.name.localeCompare(y.name));
}

/** How many accounts cannot take work now (0 = the green check, no number). */
export function issueCount(rows: readonly HealthRow[]): number {
  return rows.filter((r) => ISSUE_KINDS.has(r.kind)).length;
}
