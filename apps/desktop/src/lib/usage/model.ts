/**
 * Usage tab model: multi-provider token history → headline KPIs, daily trend
 * and the Model Breakdown table. Pure functions so the maths is unit-tested.
 *
 * Estimated cost is an **API-equivalent estimate**, never the subscription
 * bill. Fast/Premium requests are split from Standard rates; cost that cannot
 * be split (provider-reported cost for an unpriced model) is "Other".
 * Custom prices replace automatic pricing; **Map to** folds one model's tokens
 * and cost into another model (using the target's price).
 */

import { registryLabel } from "../components/settings/providers/providerDriverMeta";
import { i18n } from "../i18n/i18n.svelte";

export const USAGE_PROVIDERS = ["claude", "codex", "kimi", "antigravity", "gemini", "opencode", "cursor"] as const;
export type UsageProvider = (typeof USAGE_PROVIDERS)[number];

export const PROVIDER_LABEL: Record<UsageProvider, string> = {
  claude: "Claude",
  codex: "Codex / Astra",
  kimi: "Kimi",
  antigravity: "Antigravity",
  gemini: "Gemini",
  opencode: "OpenCode",
  cursor: "Cursor",
};

export function providerLabel(p: string): string {
  return (PROVIDER_LABEL as Record<string, string>)[p] ?? registryLabel(p) ?? p;
}

function cleanLabelPart(v: string | null | undefined): string {
  const t = v?.trim() ?? "";
  return t === "" || t === "—" || t === "-" ? "" : t;
}

/**
 * Formats a provider + account display name without repeating the provider
 * prefix (e.g. `("claude", "Claude Code")` → `"Claude Code"`).
 */
export function formatProviderAccountLabel(
  provider: string | null | undefined,
  account: string | null | undefined,
): string {
  const rawProvider = cleanLabelPart(provider);
  const acct = cleanLabelPart(account);
  const prettyProvider = rawProvider ? providerLabel(rawProvider.toLowerCase() === rawProvider ? rawProvider : rawProvider) : "";
  const resolvedProvider =
    rawProvider && rawProvider.toLowerCase() in PROVIDER_LABEL
      ? providerLabel(rawProvider.toLowerCase())
      : prettyProvider;
  if (!acct) return resolvedProvider;
  if (!rawProvider) return acct;
  const acctLower = acct.toLowerCase();
  if (
    acctLower.includes(rawProvider.toLowerCase()) ||
    (resolvedProvider && acctLower.includes(resolvedProvider.toLowerCase()))
  ) {
    return acct;
  }
  return `${resolvedProvider} ${acct}`;
}

export const USAGE_RANGES = ["24h", "7d", "30d", "90d"] as const;
export type UsageRange = (typeof USAGE_RANGES)[number];

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
export const RANGE_MS: Record<UsageRange, number> = { "24h": DAY, "7d": 7 * DAY, "30d": 30 * DAY, "90d": 90 * DAY };

export type StoredCostSource = "provider_reported" | "model_priced" | "unpriced";

export interface UsageRecord {
  id: string;
  /** Underlying turn id when a mixed-model turn expands into multiple per-model rows. */
  turnId?: string;
  /** Turn completion time (ms). */
  at: number;
  provider: string;
  account: string;
  environment: string;
  model: string;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  speed: "standard" | "fast";
  session: string;
  /** Provider-reported USD for a model without known rates (counted as Other). */
  reportedUsd?: number | null;
  /** Authoritative stored USD computed once by the daemon/harness (null when unpriced). */
  storedCostUsd?: number | null;
  /** How `storedCostUsd` was determined. */
  costSource?: StoredCostSource;
  /** True when pricing for this record is incomplete (missing rate for part/all of it). */
  incompletePricing?: boolean;
  /** Authoritative turn-level USD computed once by the daemon/harness (never re-summed from entries). */
  turnCostUsd?: number | null;
  /** How the turn-level authoritative cost was determined. */
  turnCostSource?: StoredCostSource;
  /** True when the turn as a whole has incomplete pricing. */
  turnIncompletePricing?: boolean;
  /** True when per-model reported entries disagree with the provider-reported turn total. */
  turnSplitMismatch?: boolean;
}

/** USD per 1M tokens. Cache rates fall back to the input rate when null/undefined. */
export interface ModelPrice {
  inputPerM: number;
  outputPerM: number;
  cacheReadPerM?: number | null;
  cacheWritePerM?: number | null;
  /** Fast/Ultrafast multiplier over Standard (1 = no premium). */
  fastMultiplier?: number;
}

export interface PriceOverride {
  model: string;
  inputPerM?: number | null;
  outputPerM?: number | null;
  cacheReadPerM?: number | null;
  cacheWritePerM?: number | null;
  /** Count this model as another model id (uses the target's price). */
  mapTo?: string | null;
}

export type PriceSource = "custom" | "automatic" | "unpriced";

export const PRICE_STORAGE_KEY = "tamma.desktop.usage.prices.v1";

const MAX_MAP_HOPS = 4;

export function hasCustomRate(o: PriceOverride | undefined): boolean {
  return !!o && (o.inputPerM != null || o.outputPerM != null);
}

/** Follow `mapTo` (bounded; cycles stop at the last distinct id). */
export function effectiveModel(model: string, overrides: Readonly<Record<string, PriceOverride>>): string {
  let cur = model;
  const seen = new Set([cur]);
  for (let i = 0; i < MAX_MAP_HOPS; i++) {
    const next = overrides[cur]?.mapTo?.trim();
    if (!next || seen.has(next)) break;
    seen.add(next);
    cur = next;
  }
  return cur;
}

export function resolvePrice(
  model: string,
  overrides: Readonly<Record<string, PriceOverride>>,
  book: Readonly<Record<string, ModelPrice>> = {},
): { price: ModelPrice | null; source: PriceSource } {
  const o = overrides[model];
  const auto = book[model];
  if (hasCustomRate(o)) {
    const inputPerM = o?.inputPerM ?? auto?.inputPerM ?? 0;
    return {
      source: "custom",
      price: {
        inputPerM,
        outputPerM: o?.outputPerM ?? auto?.outputPerM ?? inputPerM,
        cacheReadPerM: o?.cacheReadPerM ?? null,
        cacheWritePerM: o?.cacheWritePerM ?? null,
        fastMultiplier: auto?.fastMultiplier ?? 1,
      },
    };
  }
  return auto ? { price: auto, source: "automatic" } : { price: null, source: "unpriced" };
}

export interface CostSplit {
  standard: number;
  premium: number;
}

export function costOf(r: Pick<UsageRecord, "input" | "output" | "cacheRead" | "cacheWrite" | "speed">, p: ModelPrice): CostSplit {
  const cr = p.cacheReadPerM ?? p.inputPerM;
  const cw = p.cacheWritePerM ?? p.inputPerM;
  const standard = (r.input * p.inputPerM + r.output * p.outputPerM + r.cacheRead * cr + r.cacheWrite * cw) / 1e6;
  const mult = r.speed === "fast" ? Math.max(1, p.fastMultiplier ?? 1) : 1;
  return { standard, premium: standard * (mult - 1) };
}

export function filterRecords(
  records: readonly UsageRecord[],
  opts: { range: UsageRange; environment: string; now: number },
): UsageRecord[] {
  const since = opts.now - RANGE_MS[opts.range];
  return records.filter((r) => r.at > since && r.at <= opts.now && (opts.environment === "all" || r.environment === opts.environment));
}

export function environmentsOf(records: readonly UsageRecord[]): string[] {
  return [...new Set(records.map((r) => r.environment))].sort();
}

export interface UsageSummary {
  tokens: { input: number; output: number; cacheRead: number; cacheWrite: number; total: number };
  /** cacheRead / (input + cacheRead); null when there is no input at all. */
  cacheHitRate: number | null;
  cacheSavingsUsd: number;
  cost: { standard: number; premium: number; other: number; total: number };
  sessions: number;
  turns: number;
  providers: string[];
  unpricedModels: string[];
  /** True when at least one contributing model/record lacked a rate and reported cost. */
  incompletePricing: boolean;
  /** False when records exist but every single one is unpriced (render "unknown", never "$0.00"). */
  hasKnownCost: boolean;
  /** True when at least one turn's per-model entries disagreed with its provider-reported turn total. */
  splitMismatch?: boolean;
}

interface Priced {
  model: string;
  record: UsageRecord;
  price: ModelPrice | null;
  source: PriceSource;
  split: CostSplit;
  other: number;
  unpriced: boolean;
  incomplete: boolean;
  hasKnownCost: boolean;
  usedOverride: boolean;
}

function priceAll(records: readonly UsageRecord[], overrides: Readonly<Record<string, PriceOverride>>, book: Readonly<Record<string, ModelPrice>>): Priced[] {
  return records.map((record) => {
    const model = effectiveModel(record.model, overrides);
    const recordTokens = record.input + record.output + record.cacheRead + record.cacheWrite;
    const entryHasStoredCost = record.storedCostUsd != null && record.costSource !== "unpriced";
    const turnHasStoredCost = record.turnCostUsd != null && record.turnCostSource !== "unpriced";
    // Any stored authoritative cost (provider-reported or daemon model-priced) is immutable:
    // custom viewer rate overrides NEVER overwrite a stored cost, and custom estimates only
    // apply when the entry/turn has NO stored cost AND has reported tokens (> 0).
    if (entryHasStoredCost) {
      const usd = Math.max(0, record.storedCostUsd!);
      const isReported = record.costSource === "provider_reported";
      return {
        model,
        record,
        price: null,
        source: "automatic",
        split: { standard: isReported ? 0 : usd, premium: 0 },
        other: isReported ? usd : 0,
        unpriced: false,
        incomplete: record.incompletePricing === true,
        hasKnownCost: true,
        usedOverride: false,
      };
    }
    // Legacy provider-reported cost (`usage.cost_usd` -> `reportedUsd`, e.g. legacy Jev events)
    // is also authoritative and must be protected before resolving viewer overrides or book rates.
    if (record.reportedUsd != null) {
      const usd = Math.max(0, record.reportedUsd);
      const { price, source } = resolvePrice(model, overrides, book);
      return {
        model,
        record,
        price: null,
        source,
        split: { standard: 0, premium: 0 },
        other: usd,
        unpriced: !price,
        incomplete: record.incompletePricing === true,
        hasKnownCost: true,
        usedOverride: false,
      };
    }
    const canApplyCustom = !turnHasStoredCost && recordTokens > 0 && hasCustomRate(overrides[model]);
    if (!canApplyCustom && (record.costSource !== undefined || record.storedCostUsd !== undefined)) {
      return {
        model,
        record,
        price: null,
        source: "unpriced",
        split: { standard: 0, premium: 0 },
        other: 0,
        unpriced: true,
        incomplete: true,
        hasKnownCost: false,
        usedOverride: false,
      };
    }
    const { price, source } = resolvePrice(model, overrides, book);
    if (recordTokens === 0 && record.reportedUsd == null) {
      return {
        model,
        record,
        price: null,
        source: "unpriced",
        split: { standard: 0, premium: 0 },
        other: 0,
        unpriced: true,
        incomplete: true,
        hasKnownCost: false,
        usedOverride: false,
      };
    }
    const split = price ? costOf(record, price) : { standard: 0, premium: 0 };
    const other = price ? 0 : Math.max(0, record.reportedUsd ?? 0);
    const unpriced = !price;
    const hasKnownCost = price !== null || record.reportedUsd != null;
    return {
      model,
      record,
      price,
      source,
      split,
      other,
      unpriced,
      incomplete: !hasKnownCost || record.incompletePricing === true,
      hasKnownCost,
      usedOverride: canApplyCustom && source === "custom",
    };
  });
}

interface TurnAggregate {
  at: number;
  tokens: number;
  standard: number;
  premium: number;
  other: number;
  hasKnownCost: boolean;
  incomplete: boolean;
  splitMismatch: boolean;
  unpricedModels: string[];
}

/** Computes ONE authoritative cost per turn without re-summing per-model entries when the daemon
 *  stored an authoritative turn total. Stored turn totals are immutable; custom estimates apply
 *  only when a turn has no stored cost AND has reported tokens. */
function aggregateByTurn(priced: readonly Priced[]): TurnAggregate[] {
  const byTurn = new Map<string, Priced[]>();
  for (const p of priced) {
    const key = p.record.turnId ?? p.record.id;
    let list = byTurn.get(key);
    if (!list) {
      list = [];
      byTurn.set(key, list);
    }
    list.push(p);
  }
  const out: TurnAggregate[] = [];
  for (const entries of byTurn.values()) {
    const first = entries[0]!;
    let tokens = 0;
    let splitMismatch = false;
    let anyOverride = false;
    for (const p of entries) {
      const r = p.record;
      tokens += r.input + r.output + r.cacheRead + r.cacheWrite;
      if (r.turnSplitMismatch) splitMismatch = true;
      if (p.usedOverride) anyOverride = true;
    }
    const auth = entries.find((p) => p.record.turnCostSource !== undefined || p.record.turnCostUsd !== undefined)?.record;
    if (auth && auth.turnCostSource === "provider_reported" && auth.turnCostUsd != null) {
      out.push({
        at: first.record.at,
        tokens,
        standard: 0,
        premium: 0,
        other: Math.max(0, auth.turnCostUsd),
        hasKnownCost: true,
        incomplete: auth.turnIncompletePricing === true,
        splitMismatch,
        unpricedModels: [],
      });
    } else if (auth && auth.turnCostSource !== "unpriced" && auth.turnCostUsd != null) {
      // Stored authoritative daemon turn cost is immutable under custom overrides.
      const unpricedModels = entries.filter((p) => p.unpriced).map((p) => p.model);
      const incomplete = auth.turnIncompletePricing === true || entries.some((p) => p.incomplete);
      out.push({
        at: first.record.at,
        tokens,
        standard: Math.max(0, auth.turnCostUsd),
        premium: 0,
        other: 0,
        hasKnownCost: true,
        incomplete,
        splitMismatch,
        unpricedModels,
      });
    } else if (auth && (!anyOverride || tokens === 0)) {
      // Unpriced turn (or no reported tokens): stays unknown, never turns into $0.00.
      const unpricedModels = entries.filter((p) => p.unpriced).map((p) => p.model);
      out.push({
        at: first.record.at,
        tokens,
        standard: 0,
        premium: 0,
        other: 0,
        hasKnownCost: false,
        incomplete: true,
        splitMismatch,
        unpricedModels,
      });
    } else {
      let standard = 0;
      let premium = 0;
      let other = 0;
      let hasKnownCost = false;
      let incomplete = false;
      const unpricedModels: string[] = [];
      for (const p of entries) {
        standard += p.split.standard;
        premium += p.split.premium;
        other += p.other;
        if (p.hasKnownCost) hasKnownCost = true;
        if (p.unpriced) unpricedModels.push(p.model);
        if (p.incomplete) incomplete = true;
      }
      out.push({
        at: first.record.at,
        tokens,
        standard,
        premium,
        other,
        hasKnownCost,
        incomplete,
        splitMismatch,
        unpricedModels,
      });
    }
  }
  return out;
}

export function summarize(
  records: readonly UsageRecord[],
  overrides: Readonly<Record<string, PriceOverride>> = {},
  book: Readonly<Record<string, ModelPrice>> = {},
): UsageSummary {
  const t = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 };
  const cost = { standard: 0, premium: 0, other: 0, total: 0 };
  let savings = 0;
  const sessions = new Set<string>();
  const providers = new Set<string>();
  const unpriced = new Set<string>();
  let incompletePricing = false;
  let splitMismatch = false;
  let knownTurns = 0;
  const priced = priceAll(records, overrides, book);
  for (const p of priced) {
    const r = p.record;
    t.input += r.input;
    t.output += r.output;
    t.cacheRead += r.cacheRead;
    t.cacheWrite += r.cacheWrite;
    if (p.price) savings += (r.cacheRead * Math.max(0, p.price.inputPerM - (p.price.cacheReadPerM ?? p.price.inputPerM))) / 1e6;
    sessions.add(`${r.environment}:${r.session}`);
    providers.add(r.provider);
  }
  const turns = aggregateByTurn(priced);
  for (const turn of turns) {
    cost.standard += turn.standard;
    cost.premium += turn.premium;
    cost.other += turn.other;
    if (turn.hasKnownCost) knownTurns += 1;
    if (turn.incomplete) incompletePricing = true;
    if (turn.splitMismatch) splitMismatch = true;
    for (const m of turn.unpricedModels) unpriced.add(m);
  }
  t.total = t.input + t.output + t.cacheRead + t.cacheWrite;
  cost.total = cost.standard + cost.premium + cost.other;
  const denom = t.input + t.cacheRead;
  return {
    tokens: t,
    cacheHitRate: denom > 0 ? t.cacheRead / denom : null,
    cacheSavingsUsd: savings,
    cost,
    sessions: sessions.size,
    turns: turns.length,
    providers: [...providers].sort(),
    unpricedModels: [...unpriced].sort(),
    incompletePricing,
    hasKnownCost: records.length === 0 || knownTurns > 0,
    ...(splitMismatch ? { splitMismatch: true } : {}),
  };
}

export interface TrendPoint {
  key: string;
  label: string;
  start: number;
  tokens: number;
  cost: number;
  /** False when this bucket had records and every one was unpriced (render "unknown", never "$0.00"). */
  hasKnownCost?: boolean;
  /** True when this bucket includes at least one unpriced entry alongside priced entries. */
  incompletePricing?: boolean;
}

/** Hourly buckets for 24h, daily buckets otherwise (UTC day boundaries). */
export function trend(
  records: readonly UsageRecord[],
  range: UsageRange,
  now: number,
  overrides: Readonly<Record<string, PriceOverride>> = {},
  book: Readonly<Record<string, ModelPrice>> = {},
): TrendPoint[] {
  const step = range === "24h" ? HOUR : DAY;
  const count = Math.round(RANGE_MS[range] / step);
  const end = Math.floor(now / step) * step;
  const buckets: {
    key: string;
    label: string;
    start: number;
    tokens: number;
    cost: number;
    turns: number;
    known: number;
    incomplete: boolean;
  }[] = [];
  for (let i = count - 1; i >= 0; i--) {
    const start = end - i * step;
    const d = new Date(start);
    const label = range === "24h" ? `${String(d.getUTCHours()).padStart(2, "0")}:00` : `${d.getUTCMonth() + 1}/${d.getUTCDate()}`;
    buckets.push({ key: String(start), label, start, tokens: 0, cost: 0, turns: 0, known: 0, incomplete: false });
  }
  const first = buckets[0]?.start ?? end;
  for (const turn of aggregateByTurn(priceAll(records, overrides, book))) {
    const idx = Math.floor((turn.at - first) / step);
    const pt = buckets[idx];
    if (!pt) continue;
    pt.turns += 1;
    if (turn.hasKnownCost) pt.known += 1;
    if (turn.incomplete) pt.incomplete = true;
    pt.tokens += turn.tokens;
    pt.cost += turn.standard + turn.premium + turn.other;
  }
  return buckets.map(({ turns: n, known, incomplete, ...pt }) => ({
    ...pt,
    hasKnownCost: n === 0 || known > 0,
    incompletePricing: incomplete,
  }));
}

/** Per-model trend for a filtered model slice (e.g. `ModelDrawer`): sums each entry's own cost
 *  rather than the enclosing turn's authoritative total so mixed-model turns never display the
 *  whole turn cost inside each model's drawer. */
export function modelTrend(
  records: readonly UsageRecord[],
  range: UsageRange,
  now: number,
  overrides: Readonly<Record<string, PriceOverride>> = {},
  book: Readonly<Record<string, ModelPrice>> = {},
): TrendPoint[] {
  const step = range === "24h" ? HOUR : DAY;
  const count = Math.round(RANGE_MS[range] / step);
  const end = Math.floor(now / step) * step;
  const buckets: {
    key: string;
    label: string;
    start: number;
    tokens: number;
    cost: number;
    entries: number;
    known: number;
    incomplete: boolean;
  }[] = [];
  for (let i = count - 1; i >= 0; i--) {
    const start = end - i * step;
    const d = new Date(start);
    const label = range === "24h" ? `${String(d.getUTCHours()).padStart(2, "0")}:00` : `${d.getUTCMonth() + 1}/${d.getUTCDate()}`;
    buckets.push({ key: String(start), label, start, tokens: 0, cost: 0, entries: 0, known: 0, incomplete: false });
  }
  const first = buckets[0]?.start ?? end;
  for (const p of priceAll(records, overrides, book)) {
    const idx = Math.floor((p.record.at - first) / step);
    const pt = buckets[idx];
    if (!pt) continue;
    const r = p.record;
    pt.entries += 1;
    if (p.hasKnownCost) pt.known += 1;
    if (p.incomplete) pt.incomplete = true;
    pt.tokens += r.input + r.output + r.cacheRead + r.cacheWrite;
    pt.cost += p.split.standard + p.split.premium + p.other;
  }
  return buckets.map(({ entries: n, known, incomplete, ...pt }) => ({
    ...pt,
    hasKnownCost: n === 0 || known > 0,
    incompletePricing: incomplete,
  }));
}

export interface ModelRow {
  model: string;
  providers: string[];
  /** Original model ids folded into this row via Map to. */
  mappedFrom: string[];
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  tokens: number;
  cost: number;
  premium: number;
  turns: number;
  cacheHitRate: number | null;
  /** Estimated USD per 1M tokens (null when unpriced). */
  costPerM: number | null;
  source: PriceSource;
  incompletePricing?: boolean;
  /** False when every record for this model was unpriced (render "unknown", never "$0.00"). */
  hasKnownCost?: boolean;
}

export function modelBreakdown(
  records: readonly UsageRecord[],
  overrides: Readonly<Record<string, PriceOverride>> = {},
  book: Readonly<Record<string, ModelPrice>> = {},
): ModelRow[] {
  const rows = new Map<
    string,
    ModelRow & {
      _providers: Set<string>;
      _from: Set<string>;
      _turnIds: Set<string>;
      _incomplete: boolean;
      _hasKnownCost: boolean;
    }
  >();
  for (const p of priceAll(records, overrides, book)) {
    const r = p.record;
    let row = rows.get(p.model);
    if (!row) {
      row = {
        model: p.model,
        providers: [],
        mappedFrom: [],
        input: 0,
        output: 0,
        cacheRead: 0,
        cacheWrite: 0,
        tokens: 0,
        cost: 0,
        premium: 0,
        turns: 0,
        cacheHitRate: null,
        costPerM: null,
        source: p.source,
        _providers: new Set(),
        _from: new Set(),
        _turnIds: new Set(),
        _incomplete: false,
        _hasKnownCost: false,
      };
      rows.set(p.model, row);
    }
    row._providers.add(r.provider);
    if (r.model !== p.model) row._from.add(r.model);
    row._turnIds.add(r.turnId ?? r.id);
    row.input += r.input;
    row.output += r.output;
    row.cacheRead += r.cacheRead;
    row.cacheWrite += r.cacheWrite;
    row.tokens += r.input + r.output + r.cacheRead + r.cacheWrite;
    row.cost += p.split.standard + p.split.premium + p.other;
    row.premium += p.split.premium;
    row.turns = row._turnIds.size;
    if (p.incomplete) row._incomplete = true;
    if (p.hasKnownCost) row._hasKnownCost = true;
    if (row.source === "unpriced" && p.source !== "unpriced") row.source = p.source;
  }
  return [...rows.values()]
    .map(({ _providers, _from, _turnIds, _incomplete, _hasKnownCost, ...row }) => {
      const denom = row.input + row.cacheRead;
      return {
        ...row,
        providers: [..._providers].sort(),
        mappedFrom: [..._from].sort(),
        cacheHitRate: denom > 0 ? row.cacheRead / denom : null,
        costPerM: row.source === "unpriced" || row.tokens === 0 || !_hasKnownCost ? null : (row.cost / row.tokens) * 1e6,
        ...(_incomplete ? { incompletePricing: true } : {}),
        hasKnownCost: _hasKnownCost,
      };
    })
    .sort((a, b) => b.cost - a.cost || b.tokens - a.tokens || a.model.localeCompare(b.model));
}

/** Records that land on `model` after Map to (for the per-model drill-down). */
export function recordsForModel(records: readonly UsageRecord[], model: string, overrides: Readonly<Record<string, PriceOverride>>): UsageRecord[] {
  return records.filter((r) => effectiveModel(r.model, overrides) === model);
}

// ---------------------------------------------------------------------------
// Override persistence (per-viewer convenience; tammad's price book is canonical)
// ---------------------------------------------------------------------------

const rate = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) && v >= 0 && v < 1e6 ? v : null);

export function sanitizeOverrides(raw: unknown): Record<string, PriceOverride> {
  const out: Record<string, PriceOverride> = {};
  if (typeof raw !== "object" || raw === null) return out;
  for (const [model, v] of Object.entries(raw as Record<string, unknown>)) {
    if (!/^[A-Za-z0-9][A-Za-z0-9._:/@-]{0,127}$/.test(model) || typeof v !== "object" || v === null) continue;
    const o = v as Record<string, unknown>;
    const mapTo = typeof o["mapTo"] === "string" && /^[A-Za-z0-9][A-Za-z0-9._:/@-]{0,127}$/.test(o["mapTo"]) && o["mapTo"] !== model ? o["mapTo"] : null;
    const entry: PriceOverride = {
      model,
      inputPerM: rate(o["inputPerM"]),
      outputPerM: rate(o["outputPerM"]),
      cacheReadPerM: rate(o["cacheReadPerM"]),
      cacheWritePerM: rate(o["cacheWritePerM"]),
      mapTo,
    };
    if (hasCustomRate(entry) || entry.mapTo) out[model] = entry;
  }
  return out;
}

export function loadOverrides(storage: Storage | null): Record<string, PriceOverride> {
  try {
    const raw = storage?.getItem(PRICE_STORAGE_KEY);
    return sanitizeOverrides(raw ? JSON.parse(raw) : null);
  } catch {
    return {};
  }
}

export function saveOverrides(storage: Storage | null, overrides: Record<string, PriceOverride>): void {
  try {
    storage?.setItem(PRICE_STORAGE_KEY, JSON.stringify(sanitizeOverrides(overrides)));
  } catch {
    // Storage unavailable: overrides still apply for this session.
  }
}

// ---------------------------------------------------------------------------
// Formatting
// ---------------------------------------------------------------------------

export function fmtTokens(v: number): string {
  if (v >= 1e9) return `${(v / 1e9).toFixed(2)}B`;
  if (v >= 1e6) return `${(v / 1e6).toFixed(v >= 1e8 ? 0 : 1)}M`;
  if (v >= 1e3) return `${(v / 1e3).toFixed(v >= 1e5 ? 0 : 1)}K`;
  return String(Math.round(v));
}

export function fmtUsd(v: number): string {
  if (v > 0 && v < 0.01) return "<$0.01";
  return `$${v.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}

/** Formats a cost total honestly: `"unknown"` when all entries are unpriced, `"≥ $X, some unknown"`
 *  when at least one entry is unpriced alongside priced entries, otherwise plain `fmtUsd(v)`. */
export function fmtCost(
  v: number,
  opts: { hasKnownCost?: boolean | undefined; incompletePricing?: boolean | undefined; hasRecords?: boolean | undefined } = {},
): string {
  const hasRecords = opts.hasRecords ?? true;
  if (hasRecords && opts.hasKnownCost === false) return i18n.t("costTotal.unknown");
  if (opts.incompletePricing) return i18n.t("costTotal.someUnknown", { cost: fmtUsd(v) });
  return fmtUsd(v);
}

export function fmtPct(v: number | null, digits = 0): string {
  return v === null ? "—" : `${(v * 100).toFixed(digits)}%`;
}
