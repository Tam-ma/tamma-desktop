// Usage & Limits domain: pricing (custom price, Map to, cache fallback,
// fast premium), aggregation, trend buckets, model breakdown, override
// persistence, quota normalisation, pooling, weekly-exhaustion coupling and
// the tammad ledger buckets.
import { describe, expect, it } from "vitest";
import { demoUsageHistory } from "../../test/fixtures/demo-history";
import { DemoOps } from "../../test/fixtures/demo-ops";
import { demoSnapshot } from "../../test/fixtures/demo-data";
import {
  contextBar,
  formatCountdown,
  normalizeBudget,
  normalizeQuotaSnapshot,
  poolLimits,
  sessionRefillAt,
  weeklyExhausted,
  type LimitAccount,
} from "./limits";
import {
  providerLabel,
  costOf,
  effectiveModel,
  environmentsOf,
  filterRecords,
  fmtCost,
  fmtPct,
  fmtTokens,
  fmtUsd,
  loadOverrides,
  modelBreakdown,
  PRICE_STORAGE_KEY,
  recordsForModel,
  resolvePrice,
  sanitizeOverrides,
  saveOverrides,
  summarize,
  trend,
  type UsageRecord,
} from "./model";

const prices = { "claude-sonnet-5-5": { inputPerM: 3, outputPerM: 15, cacheReadPerM: 0.3, cacheWritePerM: 3.75, fastMultiplier: 2 } };
const NOW = Date.UTC(2026, 10, 28, 12, 0, 0);
const rec = (over: Partial<UsageRecord> = {}): UsageRecord => ({
  id: over.id ?? "r1",
  at: NOW - 60_000,
  provider: "claude",
  account: "work",
  environment: "MacBook Pro",
  model: "claude-sonnet-5-5",
  input: 1_000_000,
  output: 100_000,
  cacheRead: 3_000_000,
  cacheWrite: 0,
  speed: "standard",
  session: "s1",
  ...over,
});

function memStorage(): Storage {
  const m = new Map<string, string>();
  return {
    get length() {
      return m.size;
    },
    clear: () => m.clear(),
    getItem: (k) => m.get(k) ?? null,
    key: (i) => [...m.keys()][i] ?? null,
    removeItem: (k) => void m.delete(k),
    setItem: (k, v) => void m.set(k, v),
  };
}

describe("pricing", () => {
  it("prices standard tokens and the fast premium separately", () => {
    const p = resolvePrice("claude-sonnet-5-5", {}, prices).price!;
    const std = costOf(rec(), p);
    // 1M in × $3 + 0.1M out × $15 + 3M cache read × $0.30
    expect(std.standard).toBeCloseTo(3 + 1.5 + 0.9, 6);
    expect(std.premium).toBe(0);
    const fast = costOf(rec({ speed: "fast" }), p);
    expect(fast.premium).toBeCloseTo(fast.standard, 6); // 2× multiplier
  });

  it("custom prices win, and blank cache rates use the input rate", () => {
    const o = sanitizeOverrides({ "claude-sonnet-5-5": { inputPerM: 2, outputPerM: 10 } });
    const { price, source } = resolvePrice("claude-sonnet-5-5", o);
    expect(source).toBe("custom");
    expect(costOf(rec({ output: 0 }), price!).standard).toBeCloseTo(2 + 3 * 2, 6);
  });

  it("free tokens (0) stay 0 and unknown models are unpriced", () => {
    const o = sanitizeOverrides({ x: { inputPerM: 0, outputPerM: 0 } });
    expect(costOf(rec(), resolvePrice("x", o).price!).standard).toBe(0);
    expect(resolvePrice("antigravity-agent-1", {}).source).toBe("unpriced");
  });

  it("Map to follows chains, is cycle-safe and bounded", () => {
    const o = sanitizeOverrides({ a: { mapTo: "b" }, b: { mapTo: "c" }, c: { mapTo: "a" } });
    expect(effectiveModel("a", o)).toBe("c");
    expect(effectiveModel("zzz", o)).toBe("zzz");
    expect(sanitizeOverrides({ a: { mapTo: "a" } })).toEqual({});
  });

  it("sanitizes untrusted overrides and round-trips through storage", () => {
    expect(sanitizeOverrides({ "bad id!": { inputPerM: 1 }, ok: { inputPerM: -1, outputPerM: "x" } })).toEqual({});
    const st = memStorage();
    saveOverrides(st, { m: { model: "m", inputPerM: 1, outputPerM: 2, mapTo: null } });
    expect(JSON.parse(st.getItem(PRICE_STORAGE_KEY)!)).toHaveProperty("m");
    expect(loadOverrides(st)["m"]?.outputPerM).toBe(2);
    st.setItem(PRICE_STORAGE_KEY, "{not json");
    expect(loadOverrides(st)).toEqual({});
    expect(loadOverrides(null)).toEqual({});
  });
});

describe("aggregation", () => {
  it("summarizes tokens, cache hit rate, savings, sessions and unpriced models", () => {
    const records = [rec(), rec({ id: "r2", session: "s2", model: "mystery", reportedUsd: 1.25, cacheRead: 0 })];
    const s = summarize(records, {}, prices);
    expect(s.tokens.input).toBe(2_000_000);
    expect(s.cacheHitRate).toBeCloseTo(3 / 5, 6);
    expect(s.cacheSavingsUsd).toBeCloseTo(3 * (3 - 0.3), 6);
    expect(s.cost.other).toBe(1.25);
    expect(s.sessions).toBe(2);
    expect(s.turns).toBe(2);
    expect(s.unpricedModels).toEqual(["mystery"]);
    expect(summarize([]).cacheHitRate).toBeNull();
  });

  it("keeps stored provider-reported costs under custom overrides and formats unknown/incomplete costs", () => {
    // P1-2: custom rates on BOTH the primary model AND an unpriced helper must NEVER alter
    // a turn covered by a provider-reported cost ($0.42 stays $0.42, never $0.43).
    const customRates = sanitizeOverrides({
      "claude-sonnet-4-5": { inputPerM: 99, outputPerM: 999 },
      "custom-helper": { inputPerM: 100, outputPerM: 10_000 },
    });
    const reported = rec({
      id: "rep-1",
      turnId: "t1",
      model: "claude-sonnet-4-5",
      input: 0,
      output: 10,
      cacheRead: 0,
      storedCostUsd: 0.3,
      costSource: "provider_reported",
      turnCostUsd: 0.42,
      turnCostSource: "provider_reported",
      turnSplitMismatch: true,
    });
    const helperUnpriced = rec({
      id: "helper-u",
      turnId: "t1",
      model: "custom-helper",
      input: 0,
      output: 1000,
      cacheRead: 0,
      storedCostUsd: null,
      costSource: "unpriced",
      incompletePricing: true,
      turnCostUsd: 0.42,
      turnCostSource: "provider_reported",
      turnSplitMismatch: true,
    });
    const sumReported = summarize([reported, helperUnpriced], customRates, prices);
    expect(sumReported.turns).toBe(1);
    expect(sumReported.cost.total).toBeCloseTo(0.42, 6);
    expect(sumReported.cost.other).toBeCloseTo(0.42, 6);
    expect(sumReported.cost.standard).toBe(0);
    expect(sumReported.hasKnownCost).toBe(true);
    expect(sumReported.incompletePricing).toBe(false);
    expect(sumReported.splitMismatch).toBe(true);
    const trendReported = trend([reported, helperUnpriced], "24h", NOW, customRates, prices);
    expect(trendReported.find((p) => p.tokens > 0)!.cost).toBeCloseTo(0.42, 6);
    expect(trendReported.reduce((acc, p) => acc + p.cost, 0)).toBeCloseTo(0.42, 6);
    const rowsReported = modelBreakdown([reported, helperUnpriced], customRates, prices);
    expect(rowsReported.find((r) => r.model === "claude-sonnet-4-5")?.cost).toBeCloseTo(0.3, 6);
    expect(rowsReported.find((r) => r.model === "custom-helper")?.hasKnownCost).toBe(false);

    // Unpriced entries in a non-reported turn are never suppressed from incompletePricing.
    const unpricedOnly = rec({
      id: "unk-1",
      model: "mystery-new",
      input: 100,
      output: 50,
      cacheRead: 0,
      storedCostUsd: null,
      costSource: "unpriced",
      incompletePricing: true,
    });
    const sumUnpriced = summarize([unpricedOnly], {}, prices);
    expect(sumUnpriced.hasKnownCost).toBe(false);
    expect(sumUnpriced.incompletePricing).toBe(true);
    expect(fmtCost(sumUnpriced.cost.total, { hasKnownCost: sumUnpriced.hasKnownCost, incompletePricing: sumUnpriced.incompletePricing })).toBe("unknown");

    const singleReported = rec({
      id: "rep-only",
      turnId: "t-rep-only",
      model: "claude-sonnet-4-5",
      input: 0,
      output: 10,
      cacheRead: 0,
      storedCostUsd: 0.3,
      costSource: "provider_reported",
    });
    const sumMixed = summarize([singleReported, unpricedOnly], {}, prices);
    expect(sumMixed.hasKnownCost).toBe(true);
    expect(sumMixed.incompletePricing).toBe(true);
    expect(fmtCost(sumMixed.cost.total, { hasKnownCost: sumMixed.hasKnownCost, incompletePricing: sumMixed.incompletePricing })).toBe("≥ $0.30, some unknown");
  });

  it("keeps stored daemon turn totals immutable under custom pricing and keeps no-token turns unknown", () => {
    const customRates = sanitizeOverrides({
      "claude-sonnet-4-5": { inputPerM: 100, outputPerM: 100_000 },
      "custom-unpriced": { inputPerM: 10, outputPerM: 10 },
    });
    // P1-3a: stored $0.015 turn (model_priced) stays $0.015 under custom pricing (never $0.10).
    const storedTurn = rec({
      id: "stored-1",
      turnId: "stored-1",
      model: "claude-sonnet-4-5",
      input: 0,
      output: 1000,
      cacheRead: 0,
      storedCostUsd: 0.015,
      costSource: "model_priced",
      turnCostUsd: 0.015,
      turnCostSource: "model_priced",
    });
    const sumStored = summarize([storedTurn], customRates, prices);
    expect(sumStored.cost.total).toBeCloseTo(0.015, 6);
    expect(trend([storedTurn], "24h", NOW, customRates, prices).reduce((a, p) => a + p.cost, 0)).toBeCloseTo(0.015, 6);
    expect(modelBreakdown([storedTurn], customRates, prices)[0]!.cost).toBeCloseTo(0.015, 6);

    // P1-3b: no-token turn stays "unknown" under custom pricing (never turns into $0.00).
    const noTokens = rec({
      id: "no-tok-1",
      turnId: "no-tok-1",
      model: "claude-sonnet-4-5",
      input: 0,
      output: 0,
      cacheRead: 0,
      cacheWrite: 0,
      storedCostUsd: null,
      costSource: "unpriced",
      incompletePricing: true,
      turnCostUsd: null,
      turnCostSource: "unpriced",
      turnIncompletePricing: true,
    });
    const sumNoTok = summarize([noTokens], customRates, prices);
    expect(sumNoTok.hasKnownCost).toBe(false);
    expect(fmtCost(sumNoTok.cost.total, { hasKnownCost: sumNoTok.hasKnownCost, incompletePricing: sumNoTok.incompletePricing })).toBe("unknown");
    const ptNoTok = trend([noTokens], "24h", NOW, customRates, prices).find((p) => p.hasKnownCost === false);
    expect(ptNoTok).toBeDefined();
    expect(modelBreakdown([noTokens], customRates, prices)[0]!.hasKnownCost).toBe(false);

    // Custom pricing STILL applies when a turn has no stored cost AND has reported tokens.
    const unpricedWithTokens = rec({
      id: "unp-tok-1",
      turnId: "unp-tok-1",
      model: "custom-unpriced",
      input: 0,
      output: 1000,
      cacheRead: 0,
      cacheWrite: 0,
      storedCostUsd: null,
      costSource: "unpriced",
      incompletePricing: true,
      turnCostUsd: null,
      turnCostSource: "unpriced",
      turnIncompletePricing: true,
    });
    const sumCustom = summarize([unpricedWithTokens], customRates, prices);
    expect(sumCustom.hasKnownCost).toBe(true);
    expect(sumCustom.cost.total).toBeCloseTo(0.01, 6);

    // P2-9: legacy Jev event carrying only `usage.cost_usd` (`reportedUsd: 0.42`) is protected
    // from custom pricing overrides (stays $0.42, never overwritten to $0.01).
    const legacyJev = rec({
      id: "jev-legacy",
      turnId: "jev-legacy",
      provider: "TypeSafe",
      account: "TypeSafe/Jev",
      model: "unknown",
      input: 1000,
      output: 0,
      cacheRead: 0,
      cacheWrite: 0,
      reportedUsd: 0.42,
    });
    const jevOverride = sanitizeOverrides({ unknown: { inputPerM: 10, outputPerM: 10 } });
    const sumLegacyJev = summarize([legacyJev], jevOverride, prices);
    expect(sumLegacyJev.cost.total).toBeCloseTo(0.42, 6);
    expect(sumLegacyJev.cost.other).toBeCloseTo(0.42, 6);
    expect(trend([legacyJev], "24h", NOW, jevOverride, prices).reduce((a, p) => a + p.cost, 0)).toBeCloseTo(0.42, 6);
    expect(modelBreakdown([legacyJev], jevOverride, prices)[0]!.cost).toBeCloseTo(0.42, 6);
  });

  it("filters by range and environment", () => {
    const records = [rec(), rec({ id: "old", at: NOW - 3 * 86_400_000 }), rec({ id: "vps", environment: "Build VPS" })];
    expect(filterRecords(records, { range: "24h", environment: "all", now: NOW }).map((r) => r.id)).toEqual(["r1", "vps"]);
    expect(filterRecords(records, { range: "7d", environment: "Build VPS", now: NOW }).map((r) => r.id)).toEqual(["vps"]);
    expect(environmentsOf(records)).toEqual(["Build VPS", "MacBook Pro"]);
  });

  it("buckets the trend hourly for 24h and daily otherwise", () => {
    expect(trend([rec()], "24h", NOW)).toHaveLength(24);
    const d = trend([rec()], "7d", NOW);
    expect(d).toHaveLength(7);
    expect(d.at(-1)!.tokens).toBe(4_100_000);
    expect(d.slice(0, -1).every((p) => p.tokens === 0)).toBe(true);
  });

  it("breaks down by model, folding mapped models into their target", () => {
    const records = [rec(), rec({ id: "p", model: "claude-sonnet-5-5-preview" })];
    expect(modelBreakdown(records)).toHaveLength(2);
    const o = sanitizeOverrides({ "claude-sonnet-5-5-preview": { mapTo: "claude-sonnet-5-5" } });
    const rows = modelBreakdown(records, o, prices);
    expect(rows).toHaveLength(1);
    expect(rows[0]!.mappedFrom).toEqual(["claude-sonnet-5-5-preview"]);
    expect(rows[0]!.turns).toBe(2);
    expect(rows[0]!.costPerM).toBeGreaterThan(0);
    expect(recordsForModel(records, "claude-sonnet-5-5", o)).toHaveLength(2);
  });

  it("the 90-day demo history covers every provider and both environments", () => {
    const h = demoUsageHistory(NOW, 90);
    expect(new Set(h.map((r) => r.provider))).toEqual(new Set(["claude", "codex", "kimi", "antigravity", "gemini", "opencode", "cursor"]));
    expect(environmentsOf(h)).toEqual(["Build VPS", "MacBook Pro"]);
    expect(h.every((r) => r.at <= NOW)).toBe(true);
  });

  it("formats tokens, dollars and percentages", () => {
    expect(fmtTokens(1_234)).toBe("1.2K");
    expect(fmtTokens(12_500_000)).toBe("12.5M");
    expect(fmtUsd(0.004)).toBe("<$0.01");
    expect(fmtUsd(1234.5)).toBe("$1,234.50");
    expect(fmtPct(null)).toBe("—");
    expect(fmtPct(0.456)).toBe("46%");
  });
});

const acct = (id: string, windows: LimitAccount["windows"], over: Partial<LimitAccount> = {}): LimitAccount => ({
  id,
  provider: "claude",
  label: id,
  plan: "Max",
  authProfile: "oauth",
  environment: "local",
  status: "active",
  windows,
  credits: [],
  stale: false,
  unavailable: false,
  checkedAt: NOW,
  ...over,
});
const win = (kind: "session" | "weekly", usedPct: number | null, resetsAt: number | null) => ({ id: kind, kind, label: kind, usedPct, resetsAt, modelScope: null, badge: "" });

describe("limits", () => {
  it("normalizes tammad's quota snapshot; unavailable readings are unknown, never 0%", () => {
    const ops = new DemoOps(() => demoSnapshot(), () => NOW);
    const accounts = normalizeQuotaSnapshot(ops.handle({ op: "quota_snapshot" }));
    expect(accounts.length).toBeGreaterThanOrEqual(7);
    const gem = accounts.find((a) => a.id === "gemini:ultra")!;
    expect(gem.unavailable).toBe(true);
    expect(gem.windows.every((w) => w.usedPct === null)).toBe(true);
    expect(normalizeQuotaSnapshot({ accounts: [{ windows: [] }, null, { instance_id: "x:1", windows: [{ id: "w", used_percent: 140 }] }] })[0]!.windows[0]!.usedPct).toBe(100);
  });

  it("pools accounts per provider, soonest refill first, unknown last", () => {
    const a = acct("a", [win("session", 50, NOW + 3_600_000)]);
    const b = acct("b", [win("session", 90, NOW + 600_000)]);
    const c = acct("c", [win("session", null, null)]);
    const [pool] = poolLimits([a, c, b]);
    expect(pool!.accounts.map((x) => x.id)).toEqual(["b", "a", "c"]);
    const session = pool!.windows[0]!;
    expect(session.leftPct).toBeCloseTo((50 + 10) / 2, 6); // unknown excluded, not 0
    expect(session.segments.map((g) => g.leftPct)).toEqual([10, 50, null]);
    expect(session.nextResetAt).toBe(NOW + 600_000);
    expect(session.nextRestorePct).toBeCloseTo(90 / 2, 6);
  });

  it("marks windows an account doesn't report as gaps and dedupes the same account", () => {
    const a = acct("a", [win("session", 10, null), win("weekly", 20, null)]);
    const b = acct("b", [win("session", 30, null)]);
    const pool = poolLimits([a, b, { ...a, environment: "Build VPS" }])[0]!;
    expect(pool.accounts).toHaveLength(2);
    const weekly = pool.windows.find((w) => w.kind === "weekly")!;
    expect(weekly.segments.find((g) => g.accountId === "b")!.gap).toBe(true);
  });

  it("couples an exhausted weekly window to 0% session left until the weekly reset", () => {
    const weeklyAt = NOW + 30 * 3_600_000;
    const partial = acct("p", [win("session", 40, NOW + 3_600_000), win("weekly", 100, weeklyAt)]);
    expect(weeklyExhausted(partial)).toBe(true);
    expect(sessionRefillAt(partial)).toBe(weeklyAt);
    const seg = poolLimits([partial])[0]!.windows[0]!.segments[0]!;
    expect(seg).toMatchObject({ leftPct: 0, coupled: true, restorePct: 60, restoreAt: weeklyAt });
    const both = acct("x", [win("session", 100, weeklyAt + 1000), win("weekly", 100, weeklyAt)]);
    expect(poolLimits([both])[0]!.windows[0]!.segments[0]).toMatchObject({ restorePct: 100, restoreAt: weeklyAt + 1000 });
    const noReset = acct("n", [win("session", 40, null), win("weekly", 100, null)]);
    expect(poolLimits([noReset])[0]!.windows[0]!.segments[0]).toMatchObject({ leftPct: 0, restorePct: 0, restoreAt: null });
  });

  it("formats countdowns and the context bar", () => {
    expect(formatCountdown(90_000)).toMatch(/1m|2m/);
    expect(formatCountdown(50 * 3_600_000)).toBe("2d 2h");
    expect(contextBar({ usedTokens: 100, limitTokens: 200, compactAtTokens: 160 })).toEqual({ pct: 50, tickPct: 80 });
    expect(contextBar({ usedTokens: 500, limitTokens: 200, compactAtTokens: null })).toEqual({ pct: 100, tickPct: null });
  });

  it("reads the ledger's three buckets from micros or decimal strings", () => {
    const b = normalizeBudget({ totals: { actual_usd: { micros: 1_500_000 }, estimated_usd: { usd: "2.25" }, imputed_subscription_value_usd: { micros: 400_000_000, usd: "400.00" } }, price_book_version: "pb-7" });
    expect(b).toMatchObject({ actualUsd: 1.5, estimatedUsd: 2.25, imputedUsd: 400, priceBookVersion: "pb-7" });
    expect(normalizeBudget(null)).toMatchObject({ actualUsd: 0, priceBookVersion: "—" });
  });
});

it("shows registry product names after reload", () => {
  expect(providerLabel("glm-acp-agent")).toBe("GLM Agent");
  const [account] = normalizeQuotaSnapshot({ accounts: [{instance_id: "work", projection: {driver: "acpRegistry:kimi-code"}}] });
  expect(account?.authProfile).toBe("Kimi Code");
});
