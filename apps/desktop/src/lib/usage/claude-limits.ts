/**
 * Helpers for displaying Claude weekly limits and reset times from Claude CLI readings.
 *
 * Rules:
 * - Only show real numbers reported by the CLI (`usedPct !== null`); never invent or estimate.
 * - In chat and the model picker, show limits ONLY for the currently selected Claude model
 *   (and nothing about Claude when another provider is selected).
 * - In Settings and the usage widget, list every Claude model that has its own weekly limit,
 *   showing how much is used and when it resets.
 * - When the selected Claude account (or selected Claude model) runs out, show its reset time
 *   (when reported) and a link to Claude's own usage settings page. Never warn about accounts
 *   that aren't in use.
 */
import type { LimitAccount, LimitWindow } from "./limits";

/** Official Claude usage settings page shown when a selected Claude account runs out. */
export const CLAUDE_USAGE_SETTINGS_URL = "https://claude.ai/settings/usage";

/** True when `provider` names a Claude / Claude Code account. */
export function isClaudeProvider(provider: string | null | undefined): boolean {
  if (!provider) return false;
  const p = provider.trim().toLowerCase();
  return p === "claude" || p === "claude-code" || p === "claude_code" || p === "claudeagent" || p === "claude-agent";
}

/**
 * True when a model-scoped weekly window (`scope`, e.g. `"opus"`, `"sonnet"`, `"haiku"`,
 * or a full model id) applies to `modelId` (e.g. `"claude-opus-4-6"`, `"sonnet"`).
 */
export function claudeModelMatchesScope(modelId: string | null | undefined, scope: string | null | undefined): boolean {
  const m = (modelId ?? "").trim().toLowerCase();
  const s = (scope ?? "").trim().toLowerCase();
  if (!m || !s) return false;
  if (m === s) return true;
  const bare = m.includes("/") ? (m.split("/").pop() ?? m) : m;
  if (bare === s) return true;
  if (!/[-_/\s]/.test(s)) {
    return bare.split(/[-_\s]+/).includes(s);
  }
  return false;
}

/**
 * Every Claude model-scoped weekly window with a real CLI-reported percentage, sorted by scope.
 * Returns `[]` for non-Claude accounts.
 */
export function claudeModelWeeklyLimits(
  account: LimitAccount | undefined,
): (LimitWindow & { usedPct: number; modelScope: string })[] {
  if (!account || !isClaudeProvider(account.provider)) return [];
  return account.windows
    .filter((w): w is LimitWindow & { usedPct: number; modelScope: string } =>
      w.modelScope != null && w.modelScope.trim().length > 0 && w.usedPct !== null,
    )
    .sort((a, b) => a.modelScope.localeCompare(b.modelScope));
}

/**
 * Returns the weekly limit window for the **currently selected** Claude model on `account`:
 * - `null` when `account` is missing or is NOT a Claude account (nothing about Claude when
 *   another provider is selected).
 * - Matches ONLY a model-scoped weekly window for `modelId` with a CLI-reported percentage.
 * - Never substitutes account-wide weekly usage or invents/estimates a number when the CLI did
 *   not report one for the selected model.
 */
export function selectedClaudeWeeklyLimit(
  account: LimitAccount | undefined,
  modelId: string | null | undefined,
): (LimitWindow & { usedPct: number }) | null {
  if (!account || !isClaudeProvider(account.provider)) return null;
  if (!modelId || !modelId.trim()) return null;
  const matched = claudeModelWeeklyLimits(account).find((w) =>
    claudeModelMatchesScope(modelId, w.modelScope),
  );
  return matched ?? null;
}

/**
 * Whether the **selected** Claude account (or its selected model) is exhausted, along with the
 * CLI-reported exact reset instant (`null` when omitted or only estimated).
 */
export function selectedClaudeExhausted(
  account: LimitAccount | undefined,
  modelId: string | null | undefined,
  selectedWeekly: (LimitWindow & { usedPct: number }) | null,
  nowMs: number = Date.now(),
): { exhausted: boolean; resetsAt: number | null } {
  if (!account || !isClaudeProvider(account.provider)) {
    return { exhausted: false, resetsAt: null };
  }
  if (selectedWeekly && selectedWeekly.usedPct >= 100) {
    return { exhausted: true, resetsAt: selectedWeekly.resetsAt };
  }
  for (const r of account.rejectedWindows ?? []) {
    if (r.resetsAt !== null && r.resetsAt <= nowMs) continue;
    if (r.modelScope == null || claudeModelMatchesScope(modelId, r.modelScope)) {
      return { exhausted: true, resetsAt: r.resetsAt };
    }
  }
  const hb = account.hardBlock;
  if (hb && (hb.model == null || claudeModelMatchesScope(modelId, hb.model))) {
    return {
      exhausted: true,
      resetsAt: hb.source === "exact" ? hb.resetsAt : null,
    };
  }
  if (account.limit?.state === "out") {
    return {
      exhausted: true,
      resetsAt: account.limit.source === "exact" ? account.limit.resetsAt : null,
    };
  }
  return { exhausted: false, resetsAt: null };
}
