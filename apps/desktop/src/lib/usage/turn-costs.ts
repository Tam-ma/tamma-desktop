/**
 * Per-turn usage and API-equivalent cost totals (`provider.usage.totals`).
 *
 * Every completed turn — agents, Tamma's own chat turns, Tamma AI steps and
 * quick decisions — is recorded once in the local event store with the price
 * table it was priced with. These helpers read the totals tammad sums; they
 * never re-price anything. A token kind a tool did not report is counted in
 * `*NotReported`, never as 0.
 */
import { arr, n, obj, s } from "../ipc/daemon-ops";
import type { MessageKey } from "../i18n/catalog.en";
import { fmtCost } from "./model";

export type TotalsDimension = "run" | "role" | "agent" | "account" | "project" | "model" | "day" | "week";

export interface TurnTotals {
  key: string;
  turns: number;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  reasoning: number;
  inputNotReported: number;
  outputNotReported: number;
  cacheReadNotReported: number;
  cacheWriteNotReported: number;
  costUsd: number;
  listPriceTurns: number;
  estimatedTurns: number;
  notReportedTurns: number;
  /** Turns whose model has no price in the table yet (their cost is left out). */
  priceUnknownTurns: number;
  /** Turns with incomplete pricing (some or all contributing models unpriced). */
  incompletePricingTurns: number;
  /** Turns with an explicit known cost (reported or priced); 0 with turns > 0 renders "unknown". */
  costKnownTurns: number;
  /** Turns that resumed a session whose earlier totals were lost: their cost is unknown. */
  sessionBaselineUnknownTurns: number;
  /** Turns whose cost includes an earlier interrupted turn of their session (maybe another run's). */
  includesInterruptedTurns: number;
  /** Turns answered under a new session: their cost is an estimate from their tokens. */
  sessionChangedTurns: number;
  unpricedModels: string[];
  durationMs: number;
  priceTableVersions: string[];
}

export interface TotalsResult {
  priceTableVersion: string | null;
  total: TurnTotals;
  groups: Partial<Record<TotalsDimension, TurnTotals[]>>;
}

export interface TotalsQuery {
  project_id?: string;
  run_id?: string;
  account_id?: string;
  since_ms?: number;
  until_ms?: number;
  group_by?: TotalsDimension[];
}

const DIMENSIONS: readonly TotalsDimension[] = ["run", "role", "agent", "account", "project", "model", "day", "week"];

function totals(raw: unknown): TurnTotals {
  const o = obj(raw);
  const t = obj(o["tokens"]);
  const micros = n(o["equivalent_cost_micros"]);
  const turns = n(o["turns"]);
  const notReportedTurns = n(o["not_reported_turns"]);
  const priceUnknownTurns = n(o["price_unknown_turns"]);
  const costKnownTurns =
    typeof o["cost_known_turns"] === "number" && Number.isFinite(o["cost_known_turns"])
      ? Math.max(0, o["cost_known_turns"])
      : Math.max(0, turns - notReportedTurns - priceUnknownTurns);
  return {
    key: s(o["key"]),
    turns,
    input: n(t["input"]),
    output: n(t["output"]),
    cacheRead: n(t["cache_read"]),
    cacheWrite: n(t["cache_write"]),
    reasoning: n(t["reasoning"]),
    inputNotReported: n(t["input_not_reported"]),
    outputNotReported: n(t["output_not_reported"]),
    cacheReadNotReported: n(t["cache_read_not_reported"]),
    cacheWriteNotReported: n(t["cache_write_not_reported"]),
    costUsd: micros / 1e6,
    listPriceTurns: n(o["list_price_turns"]),
    estimatedTurns: n(o["estimated_turns"]),
    notReportedTurns,
    priceUnknownTurns,
    incompletePricingTurns: n(o["incomplete_pricing_turns"]),
    costKnownTurns,
    sessionBaselineUnknownTurns: n(o["session_baseline_unknown_turns"]),
    includesInterruptedTurns: n(o["includes_interrupted_turns"]),
    sessionChangedTurns: n(o["session_changed_turns"]),
    unpricedModels: arr(o["unpriced_models"]).filter((v): v is string => typeof v === "string"),
    durationMs: n(o["duration_ms"]),
    priceTableVersions: arr(o["price_table_versions"]).filter((v): v is string => typeof v === "string"),
  };
}

/** `provider.usage.totals` result (untrusted JSON, every field checked). */
export function normalizeTotals(raw: unknown): TotalsResult {
  const o = obj(raw);
  const groups: TotalsResult["groups"] = {};
  const g = obj(o["groups"]);
  for (const d of DIMENSIONS) {
    if (Array.isArray(g[d])) groups[d] = arr(g[d]).map(totals).sort((a, b) => b.costUsd - a.costUsd || b.turns - a.turns);
  }
  const version = s(o["price_table_version"]);
  return { priceTableVersion: version || null, total: totals(o["total"]), groups };
}

/** True when the row has turns and none of them has a known cost. */
export function costAllUnknown(t: TurnTotals): boolean {
  return t.turns > 0 && t.costKnownTurns === 0;
}

/** True when some, not all, of the row's turns lack a known cost or a full price. */
export function costIncomplete(t: TurnTotals): boolean {
  return !costAllUnknown(t) && (t.incompletePricingTurns > 0 || t.priceUnknownTurns > 0 || (t.turns > 0 && t.costKnownTurns < t.turns));
}

/** The row's cost, never `$0.00` for turns whose cost is unknown: `"unknown"` when none has a
 *  known cost, `"≥ $X, some unknown"` when some lack one; `withEstTilde` marks estimates. */
export function fmtTotalsCost(t: TurnTotals, withEstTilde = false): string {
  const hasUnknownTurn = t.turns > 0 && t.costKnownTurns < t.turns;
  const incomplete = t.incompletePricingTurns > 0 || t.priceUnknownTurns > 0 || hasUnknownTurn;
  const base = fmtCost(t.costUsd, { hasKnownCost: !costAllUnknown(t), incompletePricing: incomplete, hasRecords: t.turns > 0 });
  return withEstTilde && !incomplete && !costAllUnknown(t) && t.estimatedTurns > 0 ? `${base} ~` : base;
}

/** Tokens the tools reported (input + output + cache read + cache write + separate reasoning). */
export function reportedTokens(t: TurnTotals): number {
  return t.input + t.output + t.cacheRead + t.cacheWrite + t.reasoning;
}

/** True when at least one turn left a token kind unreported (the totals may be low). */
export function hasUnreported(t: TurnTotals): boolean {
  return t.inputNotReported + t.outputNotReported > 0 || t.notReportedTurns > 0;
}

const ROLE_KEYS: Record<string, MessageKey> = {
  chat: "role.orchestrator",
  orchestrator: "role.orchestrator",
  orc: "role.orchestrator",
  implementer: "role.implementer",
  developer: "role.developer",
  ux_designer: "role.ux_designer",
  reviewer: "role.reviewer",
  tester: "role.tester",
  qa: "role.qa",
  planner: "role.planner",
  architect: "role.architect",
  repairer: "role.repairer",
  // Canonical roles without a plainer turn label, and the names records kept before D15-1.
  product_owner: "roles.product_owner",
  devops: "roles.devops",
  sre: "roles.sre",
  pentester: "roles.pentester",
  tech_writer: "roles.tech_writer",
  researcher: "roles.researcher",
  dba: "roles.dba",
  scrum_master: "roles.scrum_master",
  support: "roles.support",
  writer: "roles.tech_writer",
  lead: "roles.product_owner",
  triager: "roles.product_owner",
  security: "roles.pentester",
  decisions: "role.decisions",
  agent: "role.agent",
};

/** Plain role name; Tamma's own turns are "Tamma". */
export function roleLabel(role: string, t: (key: MessageKey) => string): string {
  const key = ROLE_KEYS[role.toLowerCase()];
  if (key) return t(key);
  const words = role.replace(/[-_]+/g, " ").trim();
  return words ? words[0]!.toUpperCase() + words.slice(1) : t("role.agent");
}
