import { describe, expect, it } from "vitest";
import { fromProjected } from "../stores/usage.svelte";
import { formatResetTime, normalizeLimit, normalizeQuotaSnapshot, onlyTryAgain, workResumesAt } from "./limits";

/** A local time (the UI shows reset times in the person's own time zone). */
const local = (y: number, mo: number, d: number, h: number, mi: number) => new Date(y, mo - 1, d, h, mi).getTime();

describe("account limits from the hub", () => {
  it("reads state, window, reset time and source; anything else is unknown", () => {
    expect(normalizeLimit({ state: "near", used_pct: 92.4, window: "5h", resets_at_ms: 5, source: "exact", checked_at_ms: 1, stale: false }))
      .toEqual({ state: "near", usedPct: 92.4, window: "5h", windowId: null, resetsAt: 5, source: "exact", checkedAt: 1, stale: false, canAutoCheck: true });
    expect(normalizeLimit({ state: "out", can_auto_check: false })?.canAutoCheck).toBe(false);
    expect(normalizeLimit({ state: "out", used_pct: 140, source: "guess" })).toMatchObject({ usedPct: 100, source: "unknown", resetsAt: null });
    expect(normalizeLimit({ state: "exploded" })).toBeNull();
    expect(normalizeLimit(null)).toBeNull();
    const [a] = normalizeQuotaSnapshot({ accounts: [{ instance_id: "glm", limits: { state: "out", resets_at_ms: 9, source: "estimated" } }] });
    expect(a?.limit).toMatchObject({ state: "out", resetsAt: 9, source: "estimated" });
  });

  it("formats a reset as a weekday and local time, adding the date when a week or more away", () => {
    const now = local(2026, 12, 1, 9, 0); // Tue 1 Dec 2026
    expect(formatResetTime(local(2026, 12, 1, 23, 39), now)).toBe("Tue 23:39");
    expect(formatResetTime(local(2026, 12, 3, 7, 5), now)).toBe("Thu 07:05");
    expect(formatResetTime(local(2026, 12, 8, 23, 39), now)).toBe("Tue 8 Dec 23:39");
    // In the app's language: Arabic gets Arabic day names, never English.
    const ar = formatResetTime(local(2026, 12, 1, 23, 39), now, "ar");
    expect(ar).not.toMatch(/Tue/);
    expect(ar).toBe(`${new Intl.DateTimeFormat("ar", { weekday: "short" }).format(new Date(local(2026, 12, 1, 23, 39)))} ${new Intl.DateTimeFormat("ar", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format(new Date(local(2026, 12, 1, 23, 39)))}`);
  });

  it("keeps an account's limits before the first reading lands", () => {
    const projected = {
      id: "glm", provider: "GLM", account: "Work", plan: "", status: "exhausted" as const,
      live: { pct: null, resetsAt: null, observedAt: null }, passive: { pct: null, resetsAt: null, observedAt: null },
      planCap: null, models: [],
      limit: normalizeLimit({ state: "out", resets_at_ms: 9, source: "exact" }),
    };
    expect(fromProjected(projected).limit).toMatchObject({ state: "out", resetsAt: 9 });
  });

  it("says when work resumes only when every account is out", () => {
    const acct = (id: string, state: string, resets: number | null) =>
      normalizeQuotaSnapshot({ accounts: [{ instance_id: id, limits: { state, resets_at_ms: resets } }] })[0]!;
    expect(workResumesAt([acct("a", "out", 50), acct("b", "near", null)])).toBeUndefined();
    expect(workResumesAt([acct("a", "out", 50), acct("b", "out", 20)])).toBe(20);
    expect(workResumesAt([acct("a", "out", null)])).toBeNull();
    expect(workResumesAt([])).toBeUndefined();
    // An account that can't run with its tool as installed takes no work: it never hides the banner.
    const blocked = normalizeQuotaSnapshot({ accounts: [{ instance_id: "agy", status: "cannot_run", limits: { state: "ok" } }] })[0]!;
    expect(blocked.status).toBe("cannot_run");
    expect(workResumesAt([acct("a", "out", 50), blocked])).toBe(50);
    expect(workResumesAt([blocked])).toBeUndefined();
    const silent = normalizeQuotaSnapshot({ accounts: [{ instance_id: "x", limits: { state: "out", can_auto_check: false } }, { instance_id: "y", limits: { state: "out", resets_at_ms: 3, can_auto_check: false } }] });
    expect(onlyTryAgain(silent).map((a) => a.id)).toEqual(["x"]);
    const off = normalizeQuotaSnapshot({ accounts: [{ instance_id: "z", check_enabled: false, limits: { state: "out", can_auto_check: false } }] });
    expect(onlyTryAgain(off)).toEqual([]);
  });
});
