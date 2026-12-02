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

export interface UsageRecord {
  id: string;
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

/**
 * Rows from `antigravity_usage_outside` (Antigravity use outside Tamma, read on this computer)
 * → usage records. Anything malformed is dropped.
 */
/** One read of Antigravity use outside Tamma: its rows, and whether every file was read. */
export interface OutsideUsage {
  rows: UsageRecord[];
  /** False when some files were left for later (too many, or out of time). */
  complete: boolean;
  /** True when there were more calls than the answer carries (only the newest are in it). */
  trimmed: boolean;
}

/** The host's `{ rows, complete, trimmed }` answer. A missing flag counts as complete and not trimmed. */
export function normalizeOutside(raw: unknown): OutsideUsage {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return { rows: normalizeOutsideRows(raw), complete: true, trimmed: false };
  const o = raw as Record<string, unknown>;
  return { rows: normalizeOutsideRows(o["rows"]), complete: o["complete"] !== false, trimmed: o["trimmed"] === true };
}

export function normalizeOutsideRows(raw: unknown): UsageRecord[] {
  if (!Array.isArray(raw)) return [];
  const out: UsageRecord[] = [];
  for (const r of raw) {
    if (!r || typeof r !== "object") continue;
    const o = r as Record<string, unknown>;
    const n = (k: string) => (typeof o[k] === "number" && Number.isFinite(o[k]) && (o[k] as number) >= 0 ? (o[k] as number) : null);
    const s = (k: string) => (typeof o[k] === "string" && o[k] !== "" ? (o[k] as string) : null);
    const id = s("id");
    const at = n("at");
    const model = s("model");
    if (!id || at === null || !model) continue;
    out.push({
      id,
      at,
      provider: "antigravity",
      account: s("account") ?? "Outside Tamma",
      environment: s("environment") ?? "local",
      model,
      input: n("input") ?? 0,
      output: n("output") ?? 0,
      cacheRead: n("cacheRead") ?? 0,
      cacheWrite: n("cacheWrite") ?? 0,
      speed: "standard",
      session: s("session") ?? id,
    });
  }
  return out;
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
}

interface Priced {
  model: string;
  record: UsageRecord;
  price: ModelPrice | null;
  source: PriceSource;
  split: CostSplit;
  other: number;
}

function priceAll(records: readonly UsageRecord[], overrides: Readonly<Record<string, PriceOverride>>, book: Readonly<Record<string, ModelPrice>>): Priced[] {
  return records.map((record) => {
    const model = effectiveModel(record.model, overrides);
    const { price, source } = resolvePrice(model, overrides, book);
    const split = price ? costOf(record, price) : { standard: 0, premium: 0 };
    const other = price ? 0 : Math.max(0, record.reportedUsd ?? 0);
    return { model, record, price, source, split, other };
  });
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
  for (const p of priceAll(records, overrides, book)) {
    const r = p.record;
    t.input += r.input;
    t.output += r.output;
    t.cacheRead += r.cacheRead;
    t.cacheWrite += r.cacheWrite;
    cost.standard += p.split.standard;
    cost.premium += p.split.premium;
    cost.other += p.other;
    if (p.price) savings += (r.cacheRead * Math.max(0, p.price.inputPerM - (p.price.cacheReadPerM ?? p.price.inputPerM))) / 1e6;
    else unpriced.add(p.model);
    sessions.add(`${r.environment}:${r.session}`);
    providers.add(r.provider);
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
    turns: records.length,
    providers: [...providers].sort(),
    unpricedModels: [...unpriced].sort(),
  };
}

export interface TrendPoint {
  key: string;
  label: string;
  start: number;
  tokens: number;
  cost: number;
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
  const points: TrendPoint[] = [];
  for (let i = count - 1; i >= 0; i--) {
    const start = end - i * step;
    const d = new Date(start);
    const label = range === "24h" ? `${String(d.getUTCHours()).padStart(2, "0")}:00` : `${d.getUTCMonth() + 1}/${d.getUTCDate()}`;
    points.push({ key: String(start), label, start, tokens: 0, cost: 0 });
  }
  const first = points[0]?.start ?? end;
  for (const p of priceAll(records, overrides, book)) {
    const idx = Math.floor((p.record.at - first) / step);
    const pt = points[idx];
    if (!pt) continue;
    const r = p.record;
    pt.tokens += r.input + r.output + r.cacheRead + r.cacheWrite;
    pt.cost += p.split.standard + p.split.premium + p.other;
  }
  return points;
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
}

export function modelBreakdown(
  records: readonly UsageRecord[],
  overrides: Readonly<Record<string, PriceOverride>> = {},
  book: Readonly<Record<string, ModelPrice>> = {},
): ModelRow[] {
  const rows = new Map<string, ModelRow & { _providers: Set<string>; _from: Set<string> }>();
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
      };
      rows.set(p.model, row);
    }
    row._providers.add(r.provider);
    if (r.model !== p.model) row._from.add(r.model);
    row.input += r.input;
    row.output += r.output;
    row.cacheRead += r.cacheRead;
    row.cacheWrite += r.cacheWrite;
    row.tokens += r.input + r.output + r.cacheRead + r.cacheWrite;
    row.cost += p.split.standard + p.split.premium + p.other;
    row.premium += p.split.premium;
    row.turns += 1;
  }
  return [...rows.values()]
    .map(({ _providers, _from, ...row }) => {
      const denom = row.input + row.cacheRead;
      return {
        ...row,
        providers: [..._providers].sort(),
        mappedFrom: [..._from].sort(),
        cacheHitRate: denom > 0 ? row.cacheRead / denom : null,
        costPerM: row.source === "unpriced" || row.tokens === 0 ? null : (row.cost / row.tokens) * 1e6,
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

export function fmtPct(v: number | null, digits = 0): string {
  return v === null ? "—" : `${(v * 100).toFixed(digits)}%`;
}
