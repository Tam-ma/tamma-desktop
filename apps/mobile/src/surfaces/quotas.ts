/**
 * Quotas & cost (UX §3.4, DESIGN-SYSTEM §4.7–4.10): multi-account
 * `ProviderAccountChip`s, three-tier `QuotaBar`s (5h / weekly / monthly),
 * the `FailoverNotice` trail, the `PROVIDER.QUOTA.RECOVERED` badge and the
 * `BudgetRing` split by cost provenance (actual / estimated / imputed).
 *
 * Unknown is a first-class state: a window without data renders hatched
 * "unknown", never 0 %.
 */

import { control, type Control } from "../a11y/controls";
import { PROVIDER_QUOTA_RECOVERED_EVENT_TYPE } from "../contracts/governance";
import type { AccountState, BudgetSnapshot, CostProvenance, FailoverEvent, MobileCache, ProviderAccount, QuotaTier, QuotaWindowData } from "../contracts/model";
import { DAY_MS, formatAge, formatWeekdayClock } from "../core/time";

export const QUOTA_TIERS: readonly QuotaTier[] = ["5h", "weekly", "monthly"];
const TIER_LABEL: Readonly<Record<QuotaTier, string>> = { "5h": "5h", weekly: "weekly", monthly: "monthly" };
export const QUOTA_THRESHOLD = 90;

export type QuotaBarState = "ok" | "approaching" | "exhausted" | "unknown";

export interface QuotaBarVM {
  readonly key: string;
  readonly tier: QuotaTier;
  readonly label: string;
  readonly state: QuotaBarState;
  /** `null` = hatched unknown fill. */
  readonly fillPercent: number | null;
  readonly valueText: string;
  readonly resetsCaption: string | null;
  readonly accessibilityLabel: string;
}

export interface AccountChipVM {
  readonly key: string;
  readonly name: string;
  readonly accentToken: string;
  readonly state: AccountState;
  readonly stateIcon: string;
  readonly inUseLabel: string | null;
  readonly recoveredBadge: { readonly eventType: typeof PROVIDER_QUOTA_RECOVERED_EVENT_TYPE; readonly label: string } | null;
  readonly bars: readonly QuotaBarVM[];
  readonly accessibilityLabel: string;
  readonly open: Control;
}

export interface FailoverNoticeVM {
  readonly key: string;
  readonly line: string;
  readonly reason: string;
  readonly statusLabel: string;
  readonly resetsNote: string | null;
  readonly inspect: Control | null;
  readonly focused: boolean;
}

export interface BudgetRingVM {
  readonly state: "ok" | "approaching" | "exceeded";
  readonly percent: number;
  readonly centerText: string;
  readonly periodCaption: string;
  readonly segments: readonly { readonly provenance: CostProvenance; readonly cents: number; readonly percentOfCap: number; readonly label: string }[];
  readonly accessibilityLabel: string;
}

export interface QuotasVM {
  readonly accounts: readonly AccountChipVM[];
  readonly failovers: readonly FailoverNoticeVM[];
  readonly budget: BudgetRingVM | null;
  readonly allControls: readonly Control[];
}

const STATE_ICON: Readonly<Record<AccountState, string>> = { active: "●", "in-use": "◉", exhausted: "⊘", errored: "✗", unknown: "◌" };

export function quotaBar(accountId: string, tier: QuotaTier, window: QuotaWindowData | undefined, tz: number): QuotaBarVM {
  const used = window?.usedPercent ?? null;
  const state: QuotaBarState = used === null ? "unknown" : used >= 100 ? "exhausted" : used >= QUOTA_THRESHOLD ? "approaching" : "ok";
  const valueText = used === null ? "unknown" : `${Math.round(used)}%`;
  const resetsCaption = window?.resetsAt != null ? `resets ${formatWeekdayClock(window.resetsAt, tz)}` : null;
  return {
    key: `${accountId}:${tier}`,
    tier,
    label: TIER_LABEL[tier],
    state,
    fillPercent: used === null ? null : Math.min(100, Math.max(0, used)),
    valueText,
    resetsCaption,
    accessibilityLabel: `${TIER_LABEL[tier]} quota ${valueText}${state === "exhausted" ? ", exhausted" : state === "approaching" ? ", approaching limit" : ""}${resetsCaption ? `, ${resetsCaption}` : ""}`,
  };
}

function accountChip(a: ProviderAccount, nowMs: number, tz: number): AccountChipVM {
  const bars = QUOTA_TIERS.map((tier) => quotaBar(a.id, tier, a.windows.find((w) => w.tier === tier), tz));
  const recent = a.recoveredAt !== null && nowMs - a.recoveredAt < DAY_MS;
  return {
    key: a.id,
    name: a.displayName,
    accentToken: `account${Math.min(8, Math.max(1, a.accent))}`,
    state: a.state,
    stateIcon: STATE_ICON[a.state],
    inUseLabel: a.inUseBy ? `in use by ${a.inUseBy}` : null,
    recoveredBadge: recent ? { eventType: PROVIDER_QUOTA_RECOVERED_EVENT_TYPE, label: `quota recovered ${formatAge(a.recoveredAt ?? nowMs, nowMs)}` } : null,
    bars,
    accessibilityLabel: `account ${a.displayName}, ${a.state}, ${bars.map((b) => `${b.label} ${b.valueText}`).join(", ")}${recent ? ", quota recovered" : ""}`,
    open: control(`account:${a.id}:open`, "button", `Show quota details for ${a.displayName}`),
  };
}

function failoverNotice(f: FailoverEvent, cache: MobileCache, focusedId: string | null, tz: number): FailoverNoticeVM {
  const name = (id: string) => cache.accounts.find((a) => a.id === id)?.displayName ?? id;
  return {
    key: f.id,
    line: `⇄ ${name(f.fromAccountId)} → ${name(f.toAccountId)}`,
    reason: f.reason === "quota-exhausted" ? "quota window exhausted" : "sustained errors",
    statusLabel: f.status === "active" ? "handing off" : f.status === "completed" ? "completed" : "reverted — quota reset, chain restored",
    resetsNote: f.resetsAt !== null ? `resets ${formatWeekdayClock(f.resetsAt, tz)}` : null,
    inspect: f.handoffId ? control(`failover:${f.id}:inspect`, "button", `Inspect context handoff ${f.handoffId}`) : null,
    focused: f.id === focusedId,
  };
}

const dollars = (cents: number) => `$${(cents / 100).toFixed(2)}`;
const spokenDollars = (cents: number) => {
  const d = Math.floor(cents / 100);
  const c = cents % 100;
  return c === 0 ? `${d} dollars` : `${d} dollars ${c}`;
};
const PERIOD: Readonly<Record<BudgetSnapshot["period"], string>> = { day: "today", week: "this week", month: "this month" };

export function budgetRing(b: BudgetSnapshot): BudgetRingVM {
  const total = b.spendCents.actual + b.spendCents.estimated + b.spendCents.imputed;
  const percent = b.capCents > 0 ? Math.round((total / b.capCents) * 100) : 0;
  const state = percent >= 100 ? "exceeded" : percent >= QUOTA_THRESHOLD ? "approaching" : "ok";
  const provenances: CostProvenance[] = ["actual", "estimated", "imputed"];
  return {
    state,
    percent,
    centerText: dollars(total),
    periodCaption: `${percent}% of ${dollars(b.capCents)} ${PERIOD[b.period]}`,
    segments: provenances.map((p) => ({
      provenance: p,
      cents: b.spendCents[p],
      percentOfCap: b.capCents > 0 ? Math.round((b.spendCents[p] / b.capCents) * 100) : 0,
      label: `${p} ${dollars(b.spendCents[p])}`,
    })),
    accessibilityLabel: `budget ${spokenDollars(total)} of ${spokenDollars(b.capCents)} ${PERIOD[b.period]}, ${percent} percent; actual ${spokenDollars(b.spendCents.actual)}, estimated ${spokenDollars(b.spendCents.estimated)}, imputed ${spokenDollars(b.spendCents.imputed)}`,
  };
}

export function buildQuotasVM(cache: MobileCache, nowMs: number, focusedFailoverId: string | null = null, tz = 0): QuotasVM {
  const accounts = [...cache.accounts].sort((a, b) => a.chainPosition - b.chainPosition).map((a) => accountChip(a, nowMs, tz));
  const failovers = [...cache.failovers].sort((a, b) => b.at - a.at).map((f) => failoverNotice(f, cache, focusedFailoverId, tz));
  return {
    accounts,
    failovers,
    budget: cache.budget ? budgetRing(cache.budget) : null,
    allControls: [...accounts.map((a) => a.open), ...failovers.flatMap((f) => (f.inspect ? [f.inspect] : []))],
  };
}
