/**
 * Client normalization & formatting helpers for `WidgetSnapshotV1`
 * (`provider.usage.widget`), matching `crates/tamma-providers/src/widget_snapshot.rs`
 * and `docs/spec/USAGE-WIDGETS.md`.
 */
import type { LimitAccount } from "./limits";
import { isClaudeProvider } from "./claude-limits";

export type WidgetFreshness = "live" | "stale" | "offline";
export type WidgetAccountState = "active" | "low" | "exhausted" | "unknown";
export type WidgetSpendBasis = "api_equivalent" | "estimated" | "not_reported";

export interface WidgetModelLimit {
  model: string;
  label: string;
  usedPercent: number;
  resetsAtMs: number | null;
}

export interface WidgetAccount {
  id: string;
  provider: string;
  label: string;
  state: WidgetAccountState;
  /** Remaining quota (0..100). `null` when unknown — NEVER rendered as 0%. */
  remainingPercent: number | null;
  usedPercent: number | null;
  windowLabel: string | null;
  resetsAtMs: number | null;
  stale: boolean;
  /** Per-model weekly limits reported by the provider (e.g. Claude Opus/Sonnet weekly). */
  modelWeeklyLimits: WidgetModelLimit[];
}

export interface WidgetSpend {
  todayUsd: number;
  weekUsd: number;
  todayTokens: number;
  weekTokens: number;
  basis: WidgetSpendBasis;
  todayShareOfWeek: number;
}

export interface WidgetSnapshotV1 {
  version: 1;
  generatedAtMs: number;
  freshness: WidgetFreshness;
  pooledRemainingPercent: number | null;
  nextResetAtMs: number | null;
  accounts: WidgetAccount[];
  spend: WidgetSpend;
}

const VALID_FRESHNESS = new Set<WidgetFreshness>(["live", "stale", "offline"]);
const VALID_STATE = new Set<WidgetAccountState>(["active", "low", "exhausted", "unknown"]);
const VALID_BASIS = new Set<WidgetSpendBasis>(["api_equivalent", "estimated", "not_reported"]);

function num(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

export function normalizeWidgetSnapshot(raw: unknown): WidgetSnapshotV1 | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (r["version"] !== 1) return null;

  const freshness: WidgetFreshness = VALID_FRESHNESS.has(r["freshness"] as WidgetFreshness)
    ? (r["freshness"] as WidgetFreshness)
    : "live";

  const rawAccounts = Array.isArray(r["accounts"]) ? r["accounts"] : [];
  const accounts: WidgetAccount[] = [];
  for (const item of rawAccounts) {
    if (!item || typeof item !== "object") continue;
    const a = item as Record<string, unknown>;
    const id = typeof a["id"] === "string" ? a["id"] : "";
    if (!id) continue;
    const state: WidgetAccountState = VALID_STATE.has(a["state"] as WidgetAccountState)
      ? (a["state"] as WidgetAccountState)
      : "unknown";
    const remRaw = num(a["remaining_percent"] ?? a["remainingPercent"]);
    const remainingPercent = remRaw === null ? null : Math.max(0, Math.min(100, Math.round(remRaw)));
    const usedRaw = num(a["used_percent"] ?? a["usedPercent"]);
    const rawLabel = a["label"];
    const rawWindow = a["window_label"] ?? a["windowLabel"];
    const rawModels = Array.isArray(a["model_weekly_limits"] ?? a["modelWeeklyLimits"])
      ? ((a["model_weekly_limits"] ?? a["modelWeeklyLimits"]) as unknown[])
      : [];
    const modelWeeklyLimits: WidgetModelLimit[] = [];
    for (const m of rawModels) {
      if (!m || typeof m !== "object") continue;
      const mo = m as Record<string, unknown>;
      const model = typeof mo["model"] === "string" ? mo["model"].trim() : "";
      const mUsed = num(mo["used_percent"] ?? mo["usedPercent"]);
      if (!model || mUsed === null) continue;
      const mLabel = typeof mo["label"] === "string" && mo["label"].trim() ? mo["label"].trim() : model;
      modelWeeklyLimits.push({
        model,
        label: mLabel,
        usedPercent: Math.max(0, Math.min(100, mUsed)),
        resetsAtMs: num(mo["resets_at_ms"] ?? mo["resetsAtMs"]),
      });
    }
    accounts.push({
      id,
      provider: typeof a["provider"] === "string" ? a["provider"] : "unknown",
      label: typeof rawLabel === "string" && rawLabel.trim() ? rawLabel.trim() : id,
      state,
      remainingPercent,
      usedPercent: usedRaw === null ? null : Math.max(0, Math.min(100, usedRaw)),
      windowLabel: typeof rawWindow === "string" ? rawWindow : null,
      resetsAtMs: num(a["resets_at_ms"] ?? a["resetsAtMs"]),
      stale: Boolean(a["stale"]),
      modelWeeklyLimits,
    });
  }

  const rawSpend = (r["spend"] && typeof r["spend"] === "object" ? r["spend"] : {}) as Record<string, unknown>;
  const todayUsd = Math.max(0, num(rawSpend["today_usd"] ?? rawSpend["todayUsd"]) ?? 0);
  const weekUsd = Math.max(0, num(rawSpend["week_usd"] ?? rawSpend["weekUsd"]) ?? 0);
  const todayTokens = Math.max(0, Math.round(num(rawSpend["today_tokens"] ?? rawSpend["todayTokens"]) ?? 0));
  const weekTokens = Math.max(0, Math.round(num(rawSpend["week_tokens"] ?? rawSpend["weekTokens"]) ?? 0));
  const basis: WidgetSpendBasis = VALID_BASIS.has(rawSpend["basis"] as WidgetSpendBasis)
    ? (rawSpend["basis"] as WidgetSpendBasis)
    : "not_reported";
  const shareRaw = num(rawSpend["today_share_of_week"] ?? rawSpend["todayShareOfWeek"]);
  const todayShareOfWeek = shareRaw !== null
    ? Math.max(0, Math.min(1, shareRaw))
    : weekUsd > 0
      ? Math.max(0, Math.min(1, todayUsd / weekUsd))
      : 0;

  const pooledRaw = num(r["pooled_remaining_percent"] ?? r["pooledRemainingPercent"]);

  return {
    version: 1,
    generatedAtMs: num(r["generated_at_ms"] ?? r["generatedAtMs"]) ?? Date.now(),
    freshness,
    pooledRemainingPercent: pooledRaw === null ? null : Math.max(0, Math.min(100, Math.round(pooledRaw))),
    nextResetAtMs: num(r["next_reset_at_ms"] ?? r["nextResetAtMs"]),
    accounts,
    spend: {
      todayUsd,
      weekUsd,
      todayTokens,
      weekTokens,
      basis,
      todayShareOfWeek,
    },
  };
}

/** Fallback projection from `usage.accounts` before the first `usage_widget` RPC returns. */
export function buildFallbackWidgetSnapshot(accounts: readonly LimitAccount[], nowMs: number = Date.now()): WidgetSnapshotV1 {
  const mapped: WidgetAccount[] = accounts.map((a) => {
    const binding = a.limit;
    // Exclude model-scoped windows from account-wide utilization and reset fallbacks.
    const accountWindows = a.windows.filter((w) => w.modelScope == null);
    const used = binding?.usedPct ?? accountWindows.find((w) => w.usedPct !== null)?.usedPct ?? null;
    const resetsAtMs = binding?.resetsAt ?? accountWindows.find((w) => w.resetsAt !== null)?.resetsAt ?? null;
    const windowLabel = binding?.window ?? accountWindows[0]?.label ?? null;
    let state: WidgetAccountState = "unknown";
    let remainingPercent: number | null = null;
    if (binding?.state === "out") {
      state = "exhausted";
      // Never fabricate 0% remaining when utilization was not reported.
      remainingPercent = used !== null ? Math.max(0, Math.min(100, Math.round(100 - used))) : null;
    } else if (used !== null) {
      remainingPercent = Math.max(0, Math.min(100, Math.round(100 - used)));
      state = remainingPercent === 0 ? "exhausted" : binding?.state === "near" || remainingPercent <= 25 ? "low" : "active";
    }
    const modelWeeklyLimits: WidgetModelLimit[] = isClaudeProvider(a.provider)
      ? a.windows
          .filter((w): w is typeof w & { usedPct: number; modelScope: string } =>
            w.modelScope != null && w.modelScope.trim().length > 0 && w.usedPct !== null,
          )
          .sort((x, y) => x.modelScope.localeCompare(y.modelScope))
          .map((w) => ({
            model: w.modelScope,
            label: w.label,
            usedPercent: w.usedPct,
            resetsAtMs: w.resetsAt,
          }))
      : [];
    return {
      id: a.id,
      provider: a.provider,
      label: a.label || a.id,
      state,
      remainingPercent,
      usedPercent: used,
      windowLabel,
      resetsAtMs,
      stale: a.stale || Boolean(binding?.stale),
      modelWeeklyLimits,
    };
  });

  const tier = (s: WidgetAccountState) => (s === "active" || s === "low" ? 0 : s === "unknown" ? 1 : 2);
  mapped.sort((a, b) => {
    const t = tier(a.state) - tier(b.state);
    if (t !== 0) return t;
    if (tier(a.state) === 0) {
      if (a.resetsAtMs !== null && b.resetsAtMs !== null && a.resetsAtMs !== b.resetsAtMs) {
        return a.resetsAtMs - b.resetsAtMs;
      }
      if (a.resetsAtMs !== null && b.resetsAtMs === null) return -1;
      if (a.resetsAtMs === null && b.resetsAtMs !== null) return 1;
    }
    return a.label.toLowerCase().localeCompare(b.label.toLowerCase()) || a.id.localeCompare(b.id);
  });

  const reporting = mapped.map((a) => a.remainingPercent).filter((p): p is number => p !== null);
  const pooledRemainingPercent = reporting.length > 0
    ? Math.round(reporting.reduce((s, n) => s + n, 0) / reporting.length)
    : null;
  const upcomingResets = mapped.map((a) => a.resetsAtMs).filter((t): t is number => t !== null && t > nowMs);
  const nextResetAtMs = upcomingResets.length > 0 ? Math.min(...upcomingResets) : null;

  return {
    version: 1,
    generatedAtMs: nowMs,
    freshness: mapped.some((a) => a.stale) ? "stale" : "live",
    pooledRemainingPercent,
    nextResetAtMs,
    accounts: mapped,
    spend: {
      todayUsd: 0,
      weekUsd: 0,
      todayTokens: 0,
      weekTokens: 0,
      basis: "not_reported",
      todayShareOfWeek: 0,
    },
  };
}

export function formatResetCountdown(resetsAtMs: number | null, nowMs: number = Date.now()): string {
  if (resetsAtMs === null) return "";
  const diffMs = resetsAtMs - nowMs;
  if (diffMs <= 0) return "now";
  const mins = Math.max(1, Math.round(diffMs / 60_000));
  const days = Math.floor(mins / 1440);
  const hours = Math.floor((mins % 1440) / 60);
  const remMins = mins % 60;
  if (days > 0) return `${days}d ${hours}h`;
  if (hours > 0) return `${hours}h ${remMins}m`;
  return `${mins}m`;
}

export function formatUsd(usd: number): string {
  if (!Number.isFinite(usd)) return "$0.00";
  if (usd >= 1000) return `$${Math.round(usd)}`;
  return `$${usd.toFixed(2)}`;
}

export function formatCompactTokens(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens <= 0) return "0";
  if (tokens >= 1_000_000_000) return `${(tokens / 1_000_000_000).toFixed(1)}B`;
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1_000) return `${Math.round(tokens / 1_000)}k`;
  return String(Math.round(tokens));
}
