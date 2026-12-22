import { describe, expect, it } from "vitest";
import {
  buildFallbackWidgetSnapshot,
  formatCompactTokens,
  formatResetCountdown,
  formatUsd,
  normalizeWidgetSnapshot,
} from "../../usage/widget-snapshot";
import type { LimitAccount } from "../../usage/limits";

describe("widget-snapshot normalization and formatting", () => {
  it("normalizes a WidgetSnapshotV1 payload and preserves unknown as null (never 0%)", () => {
    const snap = normalizeWidgetSnapshot({
      version: 1,
      generated_at_ms: 1_797_856_000_000,
      freshness: "stale",
      pooled_remaining_percent: 62,
      next_reset_at_ms: 1_797_864_100_000,
      accounts: [
        {
          id: "claude-max",
          provider: "claude",
          label: "Claude Max",
          state: "active",
          remaining_percent: 78,
          used_percent: 22,
          window_label: "5h",
          resets_at_ms: 1_797_864_100_000,
          stale: false,
        },
        {
          id: "kimi-1",
          provider: "kimi",
          label: "Kimi",
          state: "unknown",
          remaining_percent: null,
          used_percent: null,
          window_label: null,
          resets_at_ms: null,
          stale: true,
        },
      ],
      spend: {
        today_usd: 2.49,
        week_usd: 18.4,
        today_tokens: 412_000,
        week_tokens: 3_100_000,
        basis: "api_equivalent",
        today_share_of_week: 0.135,
      },
    });

    expect(snap).not.toBeNull();
    expect(snap!.freshness).toBe("stale");
    expect(snap!.pooledRemainingPercent).toBe(62);
    expect(snap!.accounts).toHaveLength(2);
    expect(snap!.accounts[0]?.remainingPercent).toBe(78);
    expect(snap!.accounts[1]?.state).toBe("unknown");
    expect(snap!.accounts[1]?.remainingPercent).toBeNull();
    expect(snap!.spend.todayUsd).toBe(2.49);
    expect(snap!.spend.weekTokens).toBe(3_100_000);
  });

  it("sorts fallback accounts in 3 tiers: active/low by soonest reset, unknown, exhausted", () => {
    const now = 1_000_000;
    const mk = (id: string, label: string, state: "ok" | "near" | "out" | "unknown", usedPct: number | null, resetsAt: number | null): LimitAccount => ({
      id,
      provider: id,
      label,
      plan: "Pro",
      authProfile: "default",
      environment: "local",
      status: "ok",
      windows: [],
      credits: [],
      stale: false,
      unavailable: usedPct === null,
      checkedAt: now,
      limit: {
        state,
        usedPct,
        window: "5h",
        windowId: "5h",
        resetsAt,
        source: resetsAt ? "exact" : "unknown",
        checkedAt: now,
        stale: false,
        canAutoCheck: true,
      },
    });

    const snap = buildFallbackWidgetSnapshot(
      [
        mk("agy", "Antigravity", "out", 100, now + 100),
        mk("kimi", "Kimi", "unknown", null, null),
        mk("codex", "Codex", "ok", 58, now + 9_000),
        mk("claude", "Claude Max", "ok", 22, now + 2_000),
      ],
      now,
    );

    expect(snap.accounts.map((a) => a.id)).toEqual(["claude", "codex", "kimi", "agy"]);
    expect(snap.accounts[2]?.remainingPercent).toBeNull();
    expect(snap.accounts[3]?.remainingPercent).toBe(0);
    expect(snap.pooledRemainingPercent).toBe(40); // round((78 + 42 + 0) / 3)
  });

  it("formats reset countdowns, USD currency, and compact token counts cleanly", () => {
    expect(formatResetCountdown(1_000_000 + 2 * 3_600_000 + 15 * 60_000, 1_000_000)).toBe("2h 15m");
    expect(formatResetCountdown(1_000_000 + 3 * 86_400_000 + 4 * 3_600_000, 1_000_000)).toBe("3d 4h");
    expect(formatResetCountdown(1_000_000 - 1_000, 1_000_000)).toBe("now");
    expect(formatUsd(2.49)).toBe("$2.49");
    expect(formatUsd(1240.5)).toBe("$1241");
    expect(formatCompactTokens(412_000)).toBe("412k");
    expect(formatCompactTokens(3_100_000)).toBe("3.1M");
  });

  it("preserves per-model Claude weekly limits in both RPC normalization and fallback projection", () => {
    const snap = normalizeWidgetSnapshot({
      version: 1,
      generated_at_ms: 1_797_856_000_000,
      freshness: "live",
      pooled_remaining_percent: 60,
      next_reset_at_ms: 1_797_900_000_000,
      accounts: [
        {
          id: "claude-max",
          provider: "claude",
          label: "Claude Max",
          state: "active",
          remaining_percent: 60,
          used_percent: 40,
          window_label: "weekly",
          resets_at_ms: 1_797_900_000_000,
          stale: false,
          model_weekly_limits: [
            { model: "opus", label: "Opus weekly", used_percent: 82.4, resets_at_ms: 1_798_000_000_000 },
            { model: "sonnet", label: "Sonnet weekly", used_percent: 15, resets_at_ms: null },
            { model: "haiku", label: "Haiku weekly", used_percent: null, resets_at_ms: null },
          ],
        },
      ],
      spend: { today_usd: 0, week_usd: 0, today_tokens: 0, week_tokens: 0, basis: "not_reported", today_share_of_week: 0 },
    });
    expect(snap!.accounts[0]?.modelWeeklyLimits).toEqual([
      { model: "opus", label: "Opus weekly", usedPercent: 82.4, resetsAtMs: 1_798_000_000_000 },
      { model: "sonnet", label: "Sonnet weekly", usedPercent: 15, resetsAtMs: null },
    ]);

    const fallback = buildFallbackWidgetSnapshot(
      [
        {
          id: "claude-max",
          provider: "claude",
          label: "Claude Max",
          plan: "Max",
          authProfile: "default",
          environment: "local",
          status: "active",
          limit: null,
          windows: [
            { id: "weekly:sonnet", kind: "model", label: "Sonnet weekly", usedPct: 30, resetsAt: 1_798_000_000_000, modelScope: "sonnet", badge: "Live" },
            { id: "weekly:opus", kind: "model", label: "Opus weekly", usedPct: 91, resetsAt: null, modelScope: "opus", badge: "Live" },
          ],
          credits: [],
          stale: false,
          unavailable: false,
          checkedAt: 1_797_856_000_000,
        },
      ],
      1_797_856_000_000,
    );
    expect(fallback.accounts[0]?.modelWeeklyLimits).toEqual([
      { model: "opus", label: "Opus weekly", usedPercent: 91, resetsAtMs: null },
      { model: "sonnet", label: "Sonnet weekly", usedPercent: 30, resetsAtMs: 1_798_000_000_000 },
    ]);
    // Model-scoped windows never leak into account-wide utilization, resets, or window labels.
    expect(fallback.accounts[0]?.state).toBe("unknown");
    expect(fallback.accounts[0]?.remainingPercent).toBeNull();
    expect(fallback.accounts[0]?.resetsAtMs).toBeNull();
    expect(fallback.accounts[0]?.windowLabel).toBeNull();
    expect(fallback.nextResetAtMs).toBeNull();
    expect(fallback.pooledRemainingPercent).toBeNull();

    // Non-Claude accounts never populate modelWeeklyLimits in the fallback projection.
    const nonClaudeFallback = buildFallbackWidgetSnapshot(
      [
        {
          id: "acp-other",
          provider: "acp",
          label: "ACP",
          plan: "Pro",
          authProfile: "default",
          environment: "local",
          status: "active",
          limit: null,
          windows: [
            { id: "weekly:opus", kind: "model", label: "Private label", usedPct: 50, resetsAt: 1_798_000_000_000, modelScope: "opus", badge: "Live" },
          ],
          credits: [],
          stale: false,
          unavailable: false,
          checkedAt: 1_797_856_000_000,
        },
      ],
      1_797_856_000_000,
    );
    expect(nonClaudeFallback.accounts[0]?.modelWeeklyLimits).toEqual([]);
    expect(nonClaudeFallback.accounts[0]?.resetsAtMs).toBeNull();
    expect(nonClaudeFallback.accounts[0]?.windowLabel).toBeNull();

    // Exhausted account with unknown utilization preserves null remainingPercent (never fabricates 0%).
    const outNoPct = buildFallbackWidgetSnapshot(
      [
        {
          id: "claude-out",
          provider: "claude",
          label: "Claude Out",
          plan: "Max",
          authProfile: "default",
          environment: "local",
          status: "active",
          limit: {
            state: "out",
            usedPct: null,
            window: "weekly",
            windowId: "weekly",
            resetsAt: 1_798_000_000_000,
            source: "exact",
            checkedAt: 1_797_856_000_000,
            stale: false,
            canAutoCheck: true,
          },
          windows: [],
          credits: [],
          stale: false,
          unavailable: false,
          checkedAt: 1_797_856_000_000,
        },
      ],
      1_797_856_000_000,
    );
    expect(outNoPct.accounts[0]?.state).toBe("exhausted");
    expect(outNoPct.accounts[0]?.remainingPercent).toBeNull();
    expect(outNoPct.pooledRemainingPercent).toBeNull();
  });
});
