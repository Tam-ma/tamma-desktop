/**
 * Limits tab model: pools every subscription account per provider into one
 * card per window (5-hour session, 7-day weekly, monthly, model-specific).
 *
 * Rules (mirrors the owner's UX spec):
 * - One segment per account, kept in the **same column** across windows;
 *   accounts are ordered by their next session refill, soonest first.
 * - A window an account does not report is a **gap**, an unreadable window is
 *   **unknown** (hatched) — neither is ever rendered as 0%.
 * - Weekly exhaustion couples into the session window: an account with no
 *   weekly quota left contributes 0% left to the session pool, and its next
 *   refill depends on both resets.
 * - The hatched part of a segment is what its next reset restores.
 */
import { providerLabel } from "./model";
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";
import { i18n } from "../i18n/i18n.svelte";

export type WindowKind = "session" | "weekly" | "monthly" | "model";

export interface LimitWindow {
  id: string;
  kind: WindowKind;
  label: string;
  /** null = unknown (probe failed / not readable). */
  usedPct: number | null;
  resetsAt: number | null;
  modelScope: string | null;
  badge: string;
  /** The model group sharing this limit (Antigravity: "Gemini Models"), else null. */
  group?: string | null;
  /** The account's model ids in `group` (empty when they couldn't be matched). */
  groupModels?: string[];
  /** The window's length in minutes, when known (300 = 5 hours). */
  durationMins?: number | null;
}

/** One model group's windows (5-hour first, then weekly). */
export interface LimitGroup {
  name: string;
  windows: LimitWindow[];
}

export interface ResetCredit {
  id: string;
  label: string;
  windowId: string | null;
  expiresAt: number | null;
}

export interface LimitAccount {
  id: string;
  provider: string;
  label: string;
  plan: string;
  authProfile: string;
  environment: string;
  status: string;
  windows: LimitWindow[];
  credits: ResetCredit[];
  stale: boolean;
  unavailable: boolean;
  checkedAt: number | null;
  credentialGeneration?: number;
  checkEnabled?: boolean;
  /** False when the person turned the account off (checks also stop while signed out). */
  enabled?: boolean;
  probeSupported?: boolean;
  reason?: string;
  /** Stable reason code when `reason` is `cannot_run` (e.g. `agy_sign_in_unconfirmed`). */
  code?: string;
  failure?: string;
  /** Next plan renewal, where the tool exposes it. */
  renewal?: PlanRenewal | null;
  /** Why `stale` is set (`sign_in_lapsed`: a short-lived sign-in token expired). */
  staleReason?: string | null;
  /** When the account runs out and comes back (`limits` from the hub). */
  limit?: AccountLimit | null;
  /** Active hard block (whole-account or model-scoped) from `provider.quota.snapshot`. */
  hardBlock?: AccountHardBlock | null;
  /** Rejected rate-limit windows reported without a utilization percentage. */
  rejectedWindows?: RejectedWindow[];
  /**
   * Why the account's own harness plugin or config hides Tamma's tools from the model
   * (`not_loaded`, `disabled`, `tools_stripped`, `never_listed`), else null. Tamma keeps using
   * the account and never changes that config (#677).
   */
  toolsHidden?: string | null;
}

export type LimitState = "ok" | "near" | "out" | "unknown";
export type ResetSource = "exact" | "estimated" | "unknown";

export interface AccountHardBlock {
  windowId: string | null;
  model: string | null;
  resetsAt: number | null;
  source: ResetSource;
}

export interface RejectedWindow {
  windowId: string;
  modelScope: string | null;
  resetsAt: number | null;
}

/** One account's limits: state, binding window, reset time and how sure that time is. */
export interface AccountLimit {
  state: LimitState;
  usedPct: number | null;
  /** `5h`, `daily`, `weekly`, `monthly` or null. */
  window: string | null;
  /** The binding window's id (its own line is not repeated under the bar). */
  windowId?: string | null;
  resetsAt: number | null;
  source: ResetSource;
  checkedAt: number | null;
  stale: boolean;
  /** Tamma can find out by itself when it is back (a quiet read, or a known reset time). */
  canAutoCheck?: boolean;
}

/** An account at or above this share is "nearly used up" (same line as the hub's). */
export const NEARLY_USED_UP_PCT = 90;

/** The hub's `limits` object (untrusted JSON). */
export function normalizeLimit(raw: unknown): AccountLimit | null {
  const o = obj(raw);
  const state = oneOfState(o["state"]);
  if (!state) return null;
  const source = o["source"] === "exact" || o["source"] === "estimated" ? o["source"] : "unknown";
  return {
    state,
    usedPct: clampPct(nOrNull(o["used_pct"])),
    window: sOrNull(o["window"]),
    windowId: sOrNull(o["window_id"]),
    resetsAt: nOrNull(o["resets_at_ms"]),
    source,
    checkedAt: nOrNull(o["checked_at_ms"]),
    stale: b(o["stale"]),
    canAutoCheck: o["can_auto_check"] !== false,
  };
}

function oneOfState(v: unknown): LimitState | null {
  return v === "ok" || v === "near" || v === "out" || v === "unknown" ? v : null;
}

function normalizeHardBlock(raw: unknown): AccountHardBlock | null {
  const o = obj(raw);
  if (Object.keys(o).length === 0) return null;
  const rawSource = o["reset_source"];
  const source: ResetSource =
    rawSource === "exact" || rawSource === "estimated" ? rawSource : "unknown";
  return {
    windowId: sOrNull(o["window_id"]),
    model: sOrNull(o["model"]),
    resetsAt: nOrNull(o["resets_at_ms"]),
    source,
  };
}

function normalizeRejectedWindows(raw: unknown): RejectedWindow[] {
  return arr(raw)
    .map((item): RejectedWindow | null => {
      const o = obj(item);
      const windowId = sOrNull(o["window_id"]);
      if (!windowId) return null;
      return {
        windowId,
        modelScope: sOrNull(o["model_scope"]),
        resetsAt: nOrNull(o["resets_at_ms"]),
      };
    })
    .filter((w): w is RejectedWindow => w !== null);
}

/**
 * A reset time in local time, in the app's language: `Tue 23:39`, or `Tue 8 Dec 23:39` when it
 * is a week or more away.
 */
export function formatResetTime(ms: number, now: number = Date.now(), locale: string = i18n.locale): string {
  const d = new Date(ms);
  const part = (options: Intl.DateTimeFormatOptions) => new Intl.DateTimeFormat(locale, options).format(d);
  const hm = part({ hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
  const day = part({ weekday: "short" });
  if (Math.abs(ms - now) >= 6 * 86_400_000) return `${day} ${part({ day: "numeric" })} ${part({ month: "short" })} ${hm}`;
  return `${day} ${hm}`;
}

/**
 * When work resumes if every account that could run it is out: the earliest known reset
 * (null when none is known). `undefined` when some account can still run.
 */
/** Out-of-usage accounts that only Try again can check (no quiet read, no reset time). */
export function onlyTryAgain(accounts: LimitAccount[]): LimitAccount[] {
  return accounts.filter(
    (a) => a.checkEnabled !== false && a.status !== "removed" && a.limit?.state === "out" && a.limit.canAutoCheck === false && a.limit.resetsAt === null,
  );
}

export function workResumesAt(accounts: LimitAccount[]): number | null | undefined {
  // An account that can't run with its tool as installed takes no work, so it never keeps
  // "work resumes at" from showing.
  const usable = accounts.filter((a) => a.checkEnabled !== false && a.status !== "removed" && a.status !== "cannot_run");
  if (usable.length === 0 || !usable.every((a) => a.limit?.state === "out")) return undefined;
  const known = usable.map((a) => a.limit?.resetsAt ?? null).filter((t): t is number => t !== null);
  return known.length ? Math.min(...known) : null;
}

export interface PlanRenewal {
  at: number;
  kind: "renews" | "active_until";
  estimated: boolean;
}

function renewalOf(raw: unknown): PlanRenewal | null {
  const r = obj(raw);
  const at = nOrNull(r["at_ms"]);
  if (at === null) return null;
  return { at, kind: r["kind"] === "active_until" ? "active_until" : "renews", estimated: r["source"] === "estimated" };
}

const KIND_ORDER: Record<WindowKind, number> = { session: 0, weekly: 1, monthly: 2, model: 3 };

function kindOf(raw: string, modelScope: string | null): WindowKind {
  if (modelScope) return "model";
  if (raw === "session" || raw === "daily") return "session";
  if (raw === "weekly") return "weekly";
  if (raw === "monthly") return "monthly";
  return "model";
}

const clampPct = (v: number | null): number | null => (v === null ? null : Math.max(0, Math.min(100, v)));

/** `provider.quota.snapshot` → accounts (untrusted JSON, every field checked). */
/** An account read from the service: it always carries its credential generation. */
export type QuotaReading = LimitAccount & { credentialGeneration: number };

export function normalizeQuotaSnapshot(raw: unknown): QuotaReading[] {
  return arr(obj(raw)["accounts"])
    .map((a): QuotaReading | null => {
      const o = obj(a);
      const id = sOrNull(o["instance_id"]);
      if (!id) return null;
      const proj = obj(o["projection"]);
      const unavailable = b(o["unavailable"]);
      const windows = arr(o["windows"])
        .map((w): LimitWindow | null => {
          const x = obj(w);
          const wid = sOrNull(x["id"]);
          if (!wid) return null;
          const modelScope = sOrNull(x["model_scope"]);
          const group = obj(x["group"]);
          const kind = kindOf(s(x["kind"]), modelScope);
          return {
            id: wid,
            kind,
            label: s(x["label"]) || (modelScope ? `${modelScope} weekly` : kind),
            usedPct: unavailable ? null : clampPct(nOrNull(x["used_percent"])),
            resetsAt: nOrNull(x["resets_at_ms"]),
            modelScope,
            badge: s(x["badge"]),
            group: sOrNull(group["name"]),
            groupModels: arr(group["models"]).filter((m): m is string => typeof m === "string"),
            durationMins: nOrNull(x["window_duration_mins"]),
          };
        })
        .filter((w): w is LimitWindow => w !== null)
        .sort((p, q) => KIND_ORDER[p.kind] - KIND_ORDER[q.kind]);
      return {
        id,
        provider: s(proj["provider"]) || id.split(/[:/]/)[0] || "provider",
        label: s(proj["account"]) || id,
        plan: s(proj["plan"]) || "—",
        authProfile: providerLabel(s(proj["driver"])) || s(proj["billing"]) || "—",
        environment: s(proj["environment"]) || "local",
        status: s(o["status"]) || s(proj["status"]) || "unknown",
        windows,
        credits: arr(o["reset_credits"])
          .map((c): ResetCredit | null => {
            const x = obj(c);
            const cid = sOrNull(x["id"]);
            return cid ? { id: cid, label: s(x["label"]) || "Reset credit", windowId: sOrNull(x["window_id"]), expiresAt: nOrNull(x["expires_at_ms"]) } : null;
          })
          .filter((c): c is ResetCredit => c !== null),
        stale: b(o["stale"]),
        unavailable,
        checkedAt: nOrNull(o["checked_at_ms"]),
        credentialGeneration: n(o["credential_generation"]),
        probeSupported: o["probe_supported"] !== false,
        checkEnabled: o["check_enabled"] !== false,
        enabled: o["enabled"] !== false,
        reason: s(obj(o["unavailable"])["reason"]),
        code: s(obj(o["unavailable"])["code"]),
        failure: s(obj(o["unavailable"])["message"]),
        renewal: renewalOf(o["renewal"]),
        staleReason: sOrNull(o["stale_reason"]),
        limit: normalizeLimit(o["limits"]),
        hardBlock: normalizeHardBlock(o["hard_block"]),
        rejectedWindows: normalizeRejectedWindows(o["rejected_windows"]),
        toolsHidden: sOrNull(obj(o["tools_hidden"])["reason"]),
      };
    })
    .filter((a): a is QuotaReading => a !== null);
}

/** A group's fullest window (null when none is readable). */
function groupUsed(g: LimitGroup): number | null {
  const known = g.windows.map((w) => w.usedPct).filter((p): p is number => p !== null);
  return known.length ? Math.max(...known) : null;
}

/**
 * The model group that stands for the account (Antigravity reports its limits per group): the
 * one it would route to, with the most room across its 5-hour and weekly windows. Every window
 * of the account then comes from that one group. `allOut` when every group is used up.
 */
export function routedGroup(a: LimitAccount): { group: LimitGroup; allOut: boolean } | null {
  const groups = limitGroups(a.windows);
  if (!groups.length) return null;
  const ranked = groups.slice().sort((p, q) => (groupUsed(p) ?? 101) - (groupUsed(q) ?? 101));
  const group = ranked[0]!;
  return { group, allOut: groups.every((g) => (groupUsed(g) ?? 0) >= 100) };
}

/**
 * The account's window of a kind. A window for every model wins; with only model-group windows,
 * the window comes from the group the account routes to ([`routedGroup`]).
 */
function windowOf(a: LimitAccount, kind: WindowKind, scope: string | null = null): LimitWindow | undefined {
  const matching = a.windows.filter((w) => w.kind === kind && (kind !== "model" || w.modelScope === scope));
  const plain = matching.find((w) => w.group == null);
  if (plain || kind === "model") return plain;
  const routed = routedGroup(a);
  return routed?.group.windows.find((w) => w.kind === kind);
}

/** The account's model groups, in the order the tool reported them. */
export function limitGroups(windows: readonly LimitWindow[]): LimitGroup[] {
  const groups: LimitGroup[] = [];
  for (const w of windows) {
    const name = w.group;
    if (name == null) continue;
    let g = groups.find((x) => x.name === name);
    if (!g) {
      g = { name, windows: [] };
      groups.push(g);
    }
    g.windows.push(w);
  }
  return groups;
}

/** The localized name of a window ("5-hour", "Weekly"), or its own label. */
export function windowName(w: LimitWindow): string {
  if (w.kind === "session" && w.durationMins === 300) return i18n.t("limits.window.5h");
  if (w.kind === "session" && w.durationMins === 1440) return i18n.t("limits.window.daily");
  if (w.kind === "weekly") return i18n.t("limits.window.weekly");
  if (w.kind === "monthly") return i18n.t("limits.window.monthly");
  return w.label;
}

export function weeklyExhausted(a: LimitAccount): boolean {
  const w = windowOf(a, "weekly");
  return w?.usedPct != null && w.usedPct >= 100;
}

/**
 * When the account's session becomes usable / refills next. With no weekly
 * quota left this waits for both resets (null when a reset time is missing).
 */
export function sessionRefillAt(a: LimitAccount): number | null {
  const session = windowOf(a, "session") ?? a.windows[0];
  if (!session) return null;
  if (!weeklyExhausted(a)) return session.resetsAt;
  const weekly = windowOf(a, "weekly");
  if (weekly?.resetsAt == null) return null;
  if (session.usedPct != null && session.usedPct >= 100) return session.resetsAt == null ? null : Math.max(session.resetsAt, weekly.resetsAt);
  return weekly.resetsAt;
}

export interface Segment {
  accountId: string;
  /** Percent left; null = unknown (hatched). */
  leftPct: number | null;
  /** Percent this account's next reset hands back (hatched preview). */
  restorePct: number;
  restoreAt: number | null;
  /** The account does not report this window. */
  gap: boolean;
  /** Weekly exhaustion forced this session segment to 0% left. */
  coupled: boolean;
}

export interface PoolWindow {
  key: string;
  kind: WindowKind;
  label: string;
  /** Pooled percent left across accounts that report it (null = all unknown). */
  leftPct: number | null;
  segments: Segment[];
  nextResetAt: number | null;
  /** Pooled percent handed back at `nextResetAt`. */
  nextRestorePct: number;
}

export interface ProviderPool {
  provider: string;
  accounts: LimitAccount[];
  windows: PoolWindow[];
  stale: boolean;
}

function segmentFor(a: LimitAccount, kind: WindowKind, scope: string | null): Segment {
  const w = windowOf(a, kind, scope);
  // Every model group used up: the account is out, whichever window this card shows.
  if (w && w.group != null && routedGroup(a)?.allOut) {
    return { accountId: a.id, leftPct: 0, restorePct: 0, restoreAt: null, gap: false, coupled: false };
  }
  if (!w) return { accountId: a.id, leftPct: null, restorePct: 0, restoreAt: null, gap: true, coupled: false };
  if (w.usedPct === null) return { accountId: a.id, leftPct: null, restorePct: 0, restoreAt: null, gap: false, coupled: false };
  const used = w.usedPct;
  if (kind === "session" && weeklyExhausted(a)) {
    // 0% left until the week resets; then it regains either the whole session
    // (if also exhausted, once both reset) or only its unused portion.
    const at = sessionRefillAt(a);
    const restore = at === null ? 0 : used >= 100 ? 100 : 100 - used;
    return { accountId: a.id, leftPct: 0, restorePct: restore, restoreAt: at, gap: false, coupled: true };
  }
  return {
    accountId: a.id,
    leftPct: 100 - used,
    restorePct: w.resetsAt === null ? 0 : used,
    restoreAt: w.resetsAt,
    gap: false,
    coupled: false,
  };
}

function poolWindow(accounts: LimitAccount[], kind: WindowKind, scope: string | null, label: string): PoolWindow {
  const segments = accounts.map((a) => segmentFor(a, kind, scope));
  const known = segments.filter((g) => g.leftPct !== null);
  const leftPct = known.length === 0 ? null : known.reduce((t, g) => t + (g.leftPct ?? 0), 0) / known.length;
  const pending = segments.filter((g) => g.restoreAt !== null && g.restorePct > 0);
  const nextResetAt = pending.length ? Math.min(...pending.map((g) => g.restoreAt as number)) : null;
  const nextRestorePct =
    nextResetAt === null || known.length === 0
      ? 0
      : pending.filter((g) => g.restoreAt === nextResetAt).reduce((t, g) => t + g.restorePct, 0) / known.length;
  return { key: scope ? `model:${scope}` : kind, kind, label, leftPct, segments, nextResetAt, nextRestorePct };
}

const KIND_LABEL: Record<Exclude<WindowKind, "model">, string> = { session: "5-hour session", weekly: "7-day weekly", monthly: "Monthly" };

/** Pool accounts per provider, accounts ordered soonest session refill first. */
export function poolLimits(accounts: readonly LimitAccount[]): ProviderPool[] {
  const byProvider = new Map<string, LimitAccount[]>();
  // The same account reported twice (another environment / a hub) counts once.
  const seen = new Set<string>();
  for (const a of accounts) {
    const key = `${a.provider}:${a.label}`;
    if (seen.has(key)) continue;
    seen.add(key);
    const list = byProvider.get(a.provider) ?? [];
    list.push(a);
    byProvider.set(a.provider, list);
  }
  return [...byProvider.entries()]
    .map(([provider, list]) => {
      const ordered = list.slice().sort((p, q) => {
        const x = sessionRefillAt(p);
        const y = sessionRefillAt(q);
        if (x === y) return p.label.localeCompare(q.label);
        if (x === null) return 1;
        if (y === null) return -1;
        return x - y;
      });
      const windows: PoolWindow[] = [];
      for (const kind of ["session", "weekly", "monthly"] as const) {
        if (ordered.some((a) => windowOf(a, kind))) windows.push(poolWindow(ordered, kind, null, KIND_LABEL[kind]));
      }
      const scopes = [...new Set(ordered.flatMap((a) => a.windows.filter((w) => w.kind === "model" && w.modelScope).map((w) => w.modelScope as string)))].sort();
      for (const scope of scopes) {
        const label = ordered.flatMap((a) => a.windows).find((w) => w.modelScope === scope)?.label ?? `${scope} weekly`;
        windows.push(poolWindow(ordered, "model", scope, label));
      }
      return { provider, accounts: ordered, windows, stale: ordered.some((a) => a.stale) };
    })
    .sort((p, q) => p.provider.localeCompare(q.provider));
}

export function formatCountdown(ms: number): string {
  if (ms <= 0) return "now";
  const mins = Math.round(ms / 60_000);
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 48) return `${hours}h ${mins % 60}m`;
  return `${Math.floor(hours / 24)}d ${hours % 24}h`;
}

/**
 * Elapsed time since a past check, or `null` when under one minute ("just now").
 * Avoids awkward phrases like "Checked now ago" or "Checked 0m ago".
 */
export function formatElapsed(ms: number): string | null {
  if (!Number.isFinite(ms) || ms < 60_000) return null;
  const mins = Math.floor(ms / 60_000);
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 48) return `${hours}h ${mins % 60}m`;
  return `${Math.floor(hours / 24)}d ${hours % 24}h`;
}

export interface ContextWindow {
  usedTokens: number;
  limitTokens: number;
  /** Where the provider auto-compacts, when reported. */
  compactAtTokens: number | null;
}

export function contextBar(c: ContextWindow): { pct: number; tickPct: number | null } {
  const limit = Math.max(1, c.limitTokens);
  return {
    pct: Math.max(0, Math.min(100, (c.usedTokens / limit) * 100)),
    tickPct: c.compactAtTokens === null ? null : Math.max(0, Math.min(100, (c.compactAtTokens / limit) * 100)),
  };
}

// -- tammad ledger (provider.budget.status) ----------------------------------

export interface LedgerBuckets {
  actualUsd: number;
  estimatedUsd: number;
  imputedUsd: number;
  priceBookVersion: string;
  note: string;
}

export function normalizeBudget(raw: unknown): LedgerBuckets {
  const o = obj(raw);
  const totals = obj(o["totals"]);
  const usd = (k: string): number => {
    const t = obj(totals[k]);
    const micros = nOrNull(t["micros"]);
    return micros !== null ? micros / 1e6 : n(Number.parseFloat(s(t["usd"], "0")));
  };
  return {
    actualUsd: usd("actual_usd"),
    estimatedUsd: usd("estimated_usd"),
    imputedUsd: usd("imputed_subscription_value_usd"),
    priceBookVersion: s(o["price_book_version"]) || "—",
    note: s(o["note"]),
  };
}
