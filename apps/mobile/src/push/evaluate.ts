/**
 * The one notification evaluator (D7-5 D2): synced projection state →
 * user-visible local notifications. Rules live here once — category toggles,
 * quiet hours, time-sensitive opt-in, coalescing and the decision badge — and
 * platform renderers only present the result.
 *
 * Idempotent over projection state: running it twice with the same cache
 * presents nothing new, so a missed or duplicated push self-heals at the next
 * sync. Coalescing: at most one notification per object per state class; the
 * ledger remembers the fingerprint that was last notified.
 */

import type { MobileCache } from "../contracts/model";
import { formatWeekdayClock, minuteOfDay } from "../core/time";
import { links } from "../navigation/routes";

export const NOTIFICATION_CATEGORIES = ["decision", "escalation", "quota-failover", "pr-ci", "workflow-done"] as const;
export type NotificationCategory = (typeof NOTIFICATION_CATEGORIES)[number];

export interface NotificationPrefs {
  readonly categories: Readonly<Record<NotificationCategory, boolean>>;
  /** Minutes since local midnight; the window may wrap midnight. */
  readonly quietHours: { readonly startMinute: number; readonly endMinute: number } | null;
  /** Always-escalate decisions may bypass quiet hours (iOS time-sensitive / FCM high priority). */
  readonly timeSensitiveEscalations: boolean;
  readonly liveActivities: boolean;
}

export const DEFAULT_NOTIFICATION_PREFS: NotificationPrefs = Object.freeze({
  categories: Object.freeze({ decision: true, escalation: true, "quota-failover": true, "pr-ci": true, "workflow-done": true }),
  quietHours: null,
  timeSensitiveEscalations: false,
  liveActivities: true,
});

export interface LocalNotification {
  /** = coalesce key: re-presenting the same id replaces, never stacks. */
  readonly id: string;
  readonly category: NotificationCategory;
  readonly objectId: string;
  readonly title: string;
  readonly body: string;
  readonly deepLink: string;
  readonly timeSensitive: boolean;
}

/** coalesce key → fingerprint last handled (presented or deliberately suppressed). */
export type NotificationLedger = ReadonlyMap<string, string>;

export interface Evaluation {
  readonly notifications: readonly LocalNotification[];
  /** Notification ids whose object resolved elsewhere (clear them). */
  readonly dismiss: readonly string[];
  /** Badge = pending decisions only. */
  readonly badge: number;
  readonly ledger: NotificationLedger;
}

interface Candidate extends LocalNotification {
  readonly fingerprint: string;
}

export function inQuietHours(prefs: NotificationPrefs, nowMs: number, tzOffsetMinutes: number): boolean {
  if (!prefs.quietHours) return false;
  const { startMinute, endMinute } = prefs.quietHours;
  const m = minuteOfDay(nowMs, tzOffsetMinutes);
  return startMinute <= endMinute ? m >= startMinute && m < endMinute : m >= startMinute || m < endMinute;
}

function candidates(cache: MobileCache, prefs: NotificationPrefs, tz: number): Candidate[] {
  const out: Candidate[] = [];
  const accountName = (id: string) => cache.accounts.find((a) => a.id === id)?.displayName ?? id;

  for (const d of cache.decisions) {
    if (d.status !== "pending") continue;
    out.push({
      id: `decision:${d.id}`,
      fingerprint: `rev:${d.revision}`,
      category: "decision",
      objectId: d.id,
      title: `${d.alwaysEscalate ? "⚠" : "⚑"} Decision needed: ${d.title}`,
      body: `${d.subject} — ${d.whyLine}`,
      deepLink: links.decision(d.id),
      timeSensitive: d.alwaysEscalate !== null && prefs.timeSensitiveEscalations,
    });
  }
  for (const w of cache.workflows) {
    if (w.state === "escalated") {
      out.push({
        id: `workflow:${w.id}:escalated`,
        fingerprint: w.phase,
        category: "escalation",
        objectId: w.id,
        title: `⚠ ${w.title} escalated`,
        body: `${w.phase} — needs human judgment`,
        deepLink: links.workflow(w.id),
        timeSensitive: false,
      });
    }
    if (w.state === "done") {
      out.push({
        id: `workflow:${w.id}:done`,
        fingerprint: "done",
        category: "workflow-done",
        objectId: w.id,
        title: `✓ ${w.title} settled`,
        body: `${w.stages.filter((s) => s.status === "done").length}/${w.stages.length} stages done`,
        deepLink: links.workflow(w.id),
        timeSensitive: false,
      });
    }
    if (w.pr && w.pr.checks.length > 0 && w.pr.checks.every((c) => c.status !== "pending")) {
      const failed = w.pr.checks.filter((c) => c.status === "fail").map((c) => c.name);
      out.push({
        id: `workflow:${w.id}:pr`,
        fingerprint: failed.length === 0 ? "green" : `fail:${failed.join(",")}`,
        category: "pr-ci",
        objectId: w.id,
        title: failed.length === 0 ? `✓ PR #${w.pr.number} checks green` : `✗ PR #${w.pr.number} failed: ${failed[0]}`,
        body: `${w.title} — ${w.pr.checks.length - failed.length}/${w.pr.checks.length} checks passed`,
        deepLink: links.workflowPr(w.id),
        timeSensitive: false,
      });
    }
  }
  for (const f of cache.failovers) {
    if (f.status === "reverted") continue;
    out.push({
      id: `failover:${f.id}`,
      fingerprint: f.status,
      category: "quota-failover",
      objectId: f.id,
      title: "⇄ Account switched",
      body: `${accountName(f.fromAccountId)} → ${accountName(f.toAccountId)}${f.resetsAt !== null ? ` — resets ${formatWeekdayClock(f.resetsAt, tz)}` : ""}`,
      deepLink: links.failover(f.id),
      timeSensitive: false,
    });
  }
  return out;
}

export function evaluateNotifications(
  cache: MobileCache,
  prefs: NotificationPrefs,
  ledger: NotificationLedger,
  nowMs: number,
  tzOffsetMinutes = 0,
): Evaluation {
  const quiet = inQuietHours(prefs, nowMs, tzOffsetMinutes);
  const next = new Map<string, string>();
  const notifications: LocalNotification[] = [];
  const seen = new Set<string>();

  for (const c of candidates(cache, prefs, tzOffsetMinutes)) {
    if (seen.has(c.id)) continue; // one per object per state class
    seen.add(c.id);
    next.set(c.id, c.fingerprint);
    if (ledger.get(c.id) === c.fingerprint) continue; // already handled this state
    if (!prefs.categories[c.category]) continue; // toggled off: recorded, never presented
    if (quiet && !c.timeSensitive) continue; // quiet hours: only opted-in always-escalate breaks through
    const { fingerprint: _fingerprint, ...notification } = c;
    notifications.push(notification);
  }

  const dismiss = [...ledger.keys()].filter((key) => !next.has(key));
  const badge = cache.decisions.filter((d) => d.status === "pending").length;
  return { notifications, dismiss, badge, ledger: next };
}
