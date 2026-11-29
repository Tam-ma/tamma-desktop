import { describe, expect, it } from "vitest";

import { buildWakePayload } from "@tamma/saqr-protocol/push";

import { demoProjections } from "../src/app/fixtures";
import type { MobileCache } from "../src/contracts/model";
import { HOUR_MS } from "../src/core/time";
import { parseDeepLink } from "../src/navigation/routes";
import { DEFAULT_NOTIFICATION_PREFS, evaluateNotifications, type NotificationPrefs } from "../src/push/evaluate";
import { LIVE_ACTIVITY_MIN_GAP_MS, LiveActivityProjector } from "../src/push/liveActivity";
import { parseWakePayload, RECONNECT_NOTIFICATION, WakeHandler } from "../src/push/wake";
import type { SyncResult } from "../src/sync/syncClient";
import { RecordingNotifier, T0 } from "./support/doubles";

const cacheAt = (now = T0): MobileCache => ({ ...demoProjections(now), cursor: { storeId: "s", seq: 1 }, syncedAt: now });

describe("content-free wake payload", () => {
  it("accepts exactly the relay's { wakeCode } shape", () => {
    const relayPayload = buildWakePayload("wake_0123456789");
    expect(parseWakePayload(relayPayload)).toEqual({ ok: true, payload: { wakeCode: "wake_0123456789" } });
    expect(parseWakePayload(JSON.parse(JSON.stringify(relayPayload)))).toMatchObject({ ok: true });
  });

  it("refuses any payload carrying more than the wake code", () => {
    expect(parseWakePayload({ wakeCode: "wake_0123456789", title: "Decision needed: deploy prod" })).toEqual({ ok: false, error: "not-content-free" });
    expect(parseWakePayload({ t: "d", id: "x", s: 4 })).toEqual({ ok: false, error: "malformed" });
    expect(parseWakePayload({ wakeCode: "short" })).toEqual({ ok: false, error: "malformed" });
    expect(parseWakePayload(null)).toEqual({ ok: false, error: "malformed" });
    expect(parseWakePayload(["wakeCode"])).toEqual({ ok: false, error: "malformed" });
  });
});

describe("wake handler: wake → E2EE sync → local render", () => {
  function handler(sync: () => Promise<SyncResult>, cache: () => MobileCache = () => cacheAt()) {
    const notifier = new RecordingNotifier();
    let syncs = 0;
    const h = new WakeHandler({
      syncNow: () => ((syncs += 1), sync()),
      cache,
      prefs: () => DEFAULT_NOTIFICATION_PREFS,
      notifier,
      now: () => T0,
    });
    return { h, notifier, syncs: () => syncs };
  }

  it("derives notification content only from the synced cache", async () => {
    const { h, notifier, syncs } = handler(async () => ({ ok: true, applied: 3, syncedAt: T0 }));
    const out = await h.handle({ wakeCode: "wake_0123456789" });
    expect(syncs()).toBe(1);
    expect(out.kind).toBe("rendered");
    const titles = notifier.presented.map((n) => n.title);
    expect(titles).toContain("⚑ Decision needed: Review r-44 — PR #12");
    expect(notifier.presented.every((n) => !n.body.includes("wake_0123456789"))).toBe(true);
    expect(notifier.badge).toBe(3);
  });

  it("never renders anything from a content-bearing push and does not sync on it", async () => {
    const { h, notifier, syncs } = handler(async () => ({ ok: true, applied: 0, syncedAt: T0 }));
    const out = await h.handle({ wakeCode: "wake_0123456789", body: "leaked prompt text" });
    expect(out).toEqual({ kind: "refused", error: "not-content-free" });
    expect(syncs()).toBe(0);
    expect(notifier.presented).toEqual([]);
  });

  it("a failed sync shows the honest reconnect notice — no content guessing", async () => {
    const { h, notifier } = handler(async () => ({ ok: false, reason: "offline" }));
    const out = await h.handle({ wakeCode: "wake_0123456789" });
    expect(out).toEqual({ kind: "sync-failed", reason: "offline" });
    expect(notifier.presented).toEqual([RECONNECT_NOTIFICATION]);
    expect(RECONNECT_NOTIFICATION.body).toBe("workstation needs you — reconnect to see details");
  });

  it("duplicate / missed pushes self-heal: the second wake presents nothing new", async () => {
    const { h, notifier } = handler(async () => ({ ok: true, applied: 0, syncedAt: T0 }));
    await h.handle({ wakeCode: "wake_0123456789" });
    const count = notifier.presented.length;
    await h.handle({ wakeCode: "wake_0123456789" });
    expect(notifier.presented.length).toBe(count);
  });
});

describe("notification evaluator", () => {
  const prefs = (patch: Partial<NotificationPrefs> = {}): NotificationPrefs => ({ ...DEFAULT_NOTIFICATION_PREFS, ...patch });

  it("renders the five categories with deep links that land on the exact object", () => {
    const cache = cacheAt();
    const withMore: MobileCache = {
      ...cache,
      workflows: [
        ...cache.workflows,
        { ...cache.workflows[0]!, id: "wf-esc", title: "Migrate DB", state: "escalated", phase: "typed outcome: unhandleable" },
        { ...cache.workflows[0]!, id: "wf-done", title: "Docs", state: "done", pr: { number: 30, checks: [{ name: "unit", status: "fail" }] } },
      ],
    };
    const ev = evaluateNotifications(withMore, prefs(), new Map(), T0);
    const categories = new Set(ev.notifications.map((n) => n.category));
    expect(categories).toEqual(new Set(["decision", "escalation", "quota-failover", "pr-ci", "workflow-done"]));
    for (const n of ev.notifications) expect(parseDeepLink(n.deepLink)).not.toBeNull();
    expect(ev.notifications.find((n) => n.category === "pr-ci")).toMatchObject({ title: "✗ PR #30 failed: unit", deepLink: "tamma://workflow/wf-done/pr" });
    expect(ev.notifications.find((n) => n.category === "quota-failover")).toMatchObject({ title: "⇄ Account switched", deepLink: "tamma://quotas?failover=fo-1" });
  });

  it("coalesces a burst on one workflow into one notification per state class", () => {
    const cache = cacheAt();
    let ledger = new Map<string, string>();
    const presented: string[] = [];
    for (let i = 0; i < 30; i += 1) {
      const burst: MobileCache = { ...cache, workflows: [{ ...cache.workflows[0]!, state: "escalated", phase: "review" }] };
      const ev = evaluateNotifications(burst, prefs(), ledger, T0 + i);
      ledger = new Map(ev.ledger);
      presented.push(...ev.notifications.filter((n) => n.category === "escalation").map((n) => n.id));
    }
    expect(presented).toEqual(["workflow:wf-8f2:escalated"]);
  });

  it("dismisses a decision notification once it is resolved elsewhere; badge counts pending decisions only", () => {
    const cache = cacheAt();
    const first = evaluateNotifications(cache, prefs(), new Map(), T0);
    expect(first.badge).toBe(3);
    const resolved: MobileCache = { ...cache, decisions: cache.decisions.map((d) => (d.id === "dec-review-r44" ? { ...d, status: "resolved" as const } : d)) };
    const second = evaluateNotifications(resolved, prefs(), first.ledger, T0);
    expect(second.dismiss).toEqual(["decision:dec-review-r44"]);
    expect(second.badge).toBe(2);
  });

  it("quiet hours suppress everything except opted-in time-sensitive always-escalate decisions", () => {
    const cache = cacheAt();
    const quiet = { quietHours: { startMinute: 13 * 60, endMinute: 15 * 60 } }; // T0 is 14:02 UTC
    expect(evaluateNotifications(cache, prefs(quiet), new Map(), T0).notifications).toEqual([]);
    const opted = evaluateNotifications(cache, prefs({ ...quiet, timeSensitiveEscalations: true }), new Map(), T0).notifications;
    expect(opted.map((n) => n.id)).toEqual(["decision:dec-force-push"]);
    expect(opted[0]!.timeSensitive).toBe(true);
    // wrap-around window (22:00–07:00) does not include 14:02
    expect(evaluateNotifications(cache, prefs({ quietHours: { startMinute: 22 * 60, endMinute: 7 * 60 } }), new Map(), T0).notifications.length).toBeGreaterThan(0);
  });

  it("per-category toggles silence a category", () => {
    const ev = evaluateNotifications(cacheAt(), prefs({ categories: { ...DEFAULT_NOTIFICATION_PREFS.categories, decision: false } }), new Map(), T0);
    expect(ev.notifications.some((n) => n.category === "decision")).toBe(false);
    expect(ev.badge).toBe(3);
  });
});

describe("Live Activity projector", () => {
  it("starts the three activity types; lock-screen Accept is never offered for always-escalate", () => {
    const p = new LiveActivityProjector();
    const cache = cacheAt();
    const withFailover: MobileCache = { ...cache, failovers: [{ ...cache.failovers[0]!, status: "active" }] };
    const ops = p.project(withFailover, T0, true);
    expect(ops.map((o) => o.op)).toEqual(["start", "start", "start"]);
    const kinds = ops.map((o) => (o.op === "start" ? o.content.kind : null));
    expect(kinds).toEqual(["workflow-progress", "decision-pending", "quota-failover"]);

    const forcePushFirst: MobileCache = { ...cache, decisions: cache.decisions.filter((d) => d.id === "dec-force-push") };
    const q = new LiveActivityProjector();
    const decisionOp = q.project(forcePushFirst, T0, true).find((o) => o.op === "start" && o.content.kind === "decision-pending");
    expect(decisionOp && decisionOp.op === "start" ? decisionOp.content.actions : null).toEqual(["open"]);
  });

  it("rate-limits updates to one per 30 s per activity and ends immediately on resolution", () => {
    const p = new LiveActivityProjector();
    const cache = cacheAt();
    p.project(cache, T0, true);
    const progressed = (pct: number): MobileCache => ({ ...cache, workflows: cache.workflows.map((w) => (w.id === "wf-8f2" ? { ...w, progressPercent: pct } : w)) });
    expect(p.project(progressed(60), T0 + 1_000, true)).toEqual([]); // inside the gap: coalesced
    expect(p.project(progressed(61), T0 + 2_000, true)).toEqual([]);
    const later = p.project(progressed(62), T0 + LIVE_ACTIVITY_MIN_GAP_MS, true);
    expect(later).toHaveLength(1);
    expect(later[0]).toMatchObject({ op: "update", content: { progressPercent: 62 } });

    const allResolved: MobileCache = { ...progressed(62), decisions: cache.decisions.map((d) => ({ ...d, status: "resolved" as const })) };
    expect(p.project(allResolved, T0 + LIVE_ACTIVITY_MIN_GAP_MS + 1, true)).toEqual([{ op: "end", activityId: "decisions" }]);
  });

  it("ends everything when the user turns Live Activities off", () => {
    const p = new LiveActivityProjector();
    p.project(cacheAt(), T0, true);
    expect(p.project(cacheAt(), T0 + HOUR_MS, false).every((o) => o.op === "end")).toBe(true);
  });
});
