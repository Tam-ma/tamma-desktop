import { describe, expect, it } from "vitest";
import {
  CLAUDE_USAGE_SETTINGS_URL,
  claudeModelMatchesScope,
  claudeModelWeeklyLimits,
  isClaudeProvider,
  selectedClaudeExhausted,
  selectedClaudeWeeklyLimit,
} from "./claude-limits";
import type { LimitAccount } from "./limits";

const claudeAccount = (
  over: {
    windows?: LimitAccount["windows"];
    limit?: LimitAccount["limit"];
    hardBlock?: LimitAccount["hardBlock"];
    rejectedWindows?: LimitAccount["rejectedWindows"];
  } = {},
): LimitAccount => ({
  id: "claude-work",
  provider: "claude",
  label: "Claude Code (work)",
  plan: "Pro",
  authProfile: "default",
  environment: "local",
  status: "active",
  limit: over.limit !== undefined ? over.limit : {
    state: "ok",
    usedPct: 40,
    window: "weekly",
    windowId: "weekly",
    resetsAt: 1_800_000_000_000,
    source: "exact",
    checkedAt: 1_799_000_000_000,
    stale: false,
    canAutoCheck: true,
  },
  windows: over.windows ?? [
    { id: "session", kind: "session", label: "5-hour", usedPct: 12, resetsAt: 1_799_010_000_000, modelScope: null, badge: "Live" },
    { id: "weekly", kind: "weekly", label: "Weekly", usedPct: 40, resetsAt: 1_800_000_000_000, modelScope: null, badge: "Live" },
    { id: "weekly:opus", kind: "model", label: "Opus weekly", usedPct: 85, resetsAt: 1_800_100_000_000, modelScope: "opus", badge: "Live" },
    { id: "weekly:sonnet", kind: "model", label: "Sonnet weekly", usedPct: 22, resetsAt: null, modelScope: "sonnet", badge: "Live" },
    { id: "weekly:haiku", kind: "model", label: "Haiku weekly", usedPct: null, resetsAt: null, modelScope: "haiku", badge: "Live" },
  ],
  ...(over.hardBlock !== undefined ? { hardBlock: over.hardBlock } : {}),
  ...(over.rejectedWindows !== undefined ? { rejectedWindows: over.rejectedWindows } : {}),
  credits: [],
  stale: false,
  unavailable: false,
  checkedAt: 1_799_000_000_000,
});

const codexAccount = (): LimitAccount => ({
  id: "codex-work",
  provider: "codex",
  label: "Codex (work)",
  plan: "Plus",
  authProfile: "default",
  environment: "local",
  status: "active",
  limit: null,
  windows: [
    { id: "weekly", kind: "weekly", label: "Weekly", usedPct: 60, resetsAt: 1_800_000_000_000, modelScope: null, badge: "Live" },
  ],
  credits: [],
  stale: false,
  unavailable: false,
  checkedAt: 1_799_000_000_000,
});

describe("claude-limits", () => {
  it("recognizes Claude providers and excludes non-Claude providers", () => {
    expect(isClaudeProvider("claude")).toBe(true);
    expect(isClaudeProvider("claude-code")).toBe(true);
    expect(isClaudeProvider("codex")).toBe(false);
    expect(isClaudeProvider("gemini")).toBe(false);
    expect(isClaudeProvider(null)).toBe(false);
  });

  it("matches Claude model families cleanly without cross-family false positives", () => {
    expect(claudeModelMatchesScope("claude-opus-4-6", "opus")).toBe(true);
    expect(claudeModelMatchesScope("anthropic/claude-sonnet-4-6", "sonnet")).toBe(true);
    expect(claudeModelMatchesScope("claude-sonnet-4-6", "opus")).toBe(false);
    expect(claudeModelMatchesScope("gpt-5", "opus")).toBe(false);
  });

  it("returns only the selected Claude model weekly limit and leaves missing numbers out", () => {
    const claude = claudeAccount();
    expect(selectedClaudeWeeklyLimit(claude, "claude-opus-4-6")?.id).toBe("weekly:opus");
    expect(selectedClaudeWeeklyLimit(claude, "claude-sonnet-4-6")?.id).toBe("weekly:sonnet");
    // Model with no reported per-model number returns null (never substitutes account-wide weekly).
    expect(selectedClaudeWeeklyLimit(claude, "claude-haiku-4-5")).toBeNull();
    // Non-Claude provider returns null (nothing about Claude when another provider is selected).
    expect(selectedClaudeWeeklyLimit(codexAccount(), "gpt-5")).toBeNull();
  });

  it("lists every Claude model with a reported weekly number and omits null percentages", () => {
    const models = claudeModelWeeklyLimits(claudeAccount());
    expect(models.map((w) => w.modelScope)).toEqual(["opus", "sonnet"]);
    expect(claudeModelWeeklyLimits(codexAccount())).toEqual([]);
  });

  it("detects selected Claude exhaustion with exact reset time, isolates models, and omits estimates", () => {
    expect(CLAUDE_USAGE_SETTINGS_URL).toBe("https://claude.ai/settings/usage");
    const claude = claudeAccount({
      windows: [
        { id: "weekly:opus", kind: "model", label: "Opus weekly", usedPct: 100, resetsAt: 1_800_100_000_000, modelScope: "opus", badge: "Live" },
        { id: "weekly:sonnet", kind: "model", label: "Sonnet weekly", usedPct: 22, resetsAt: null, modelScope: "sonnet", badge: "Live" },
      ],
    });
    const opusWin = selectedClaudeWeeklyLimit(claude, "claude-opus-4-6");
    const sonnetWin = selectedClaudeWeeklyLimit(claude, "claude-sonnet-4-6");
    expect(selectedClaudeExhausted(claude, "claude-opus-4-6", opusWin)).toEqual({
      exhausted: true,
      resetsAt: 1_800_100_000_000,
    });
    expect(selectedClaudeExhausted(claude, "claude-sonnet-4-6", sonnetWin)).toEqual({
      exhausted: false,
      resetsAt: null,
    });
    expect(selectedClaudeExhausted(codexAccount(), "gpt-5", null)).toEqual({
      exhausted: false,
      resetsAt: null,
    });

    // Model-scoped rejected event without a utilization percentage exhausts only Opus, and
    // expired rejections are ignored once their reset time passes.
    const rejectedOpus = claudeAccount({
      windows: [],
      rejectedWindows: [{ windowId: "weekly:opus", modelScope: "opus", resetsAt: 1_800_200_000_000 }],
    });
    expect(selectedClaudeExhausted(rejectedOpus, "claude-opus-4-6", null, 1_800_100_000_000)).toEqual({
      exhausted: true,
      resetsAt: 1_800_200_000_000,
    });
    expect(selectedClaudeExhausted(rejectedOpus, "claude-opus-4-6", null, 1_800_200_000_001)).toEqual({
      exhausted: false,
      resetsAt: null,
    });
    expect(selectedClaudeExhausted(rejectedOpus, "claude-sonnet-4-6", null, 1_800_100_000_000)).toEqual({
      exhausted: false,
      resetsAt: null,
    });

    // Estimated reset times are excluded (no estimates).
    const estimatedOut = claudeAccount({
      windows: [],
      limit: {
        state: "out",
        usedPct: null,
        window: "weekly",
        windowId: "weekly",
        resetsAt: 1_800_300_000_000,
        source: "estimated",
        checkedAt: 1_799_000_000_000,
        stale: false,
        canAutoCheck: true,
      },
    });
    expect(selectedClaudeExhausted(estimatedOut, "claude-sonnet-4-6", null)).toEqual({
      exhausted: true,
      resetsAt: null,
    });
  });
});
