/**
 * Pure formatting helpers for review thread headers.
 */

const TOOL_NAMES: Record<string, string> = {
  codex: "Codex",
  claude: "Claude",
  gemini: "Gemini",
  kimi: "Kimi",
  antigravity: "Antigravity",
  opencode: "OpenCode",
  cursor: "Cursor",
};

/**
 * Formats a reviewer heading from tool/provider name and account name:
 * - Shows the tool name once when they are equal (case-insensitive, trimmed).
 * - Shows `"Tool (account name)"` when they differ.
 * - Falls back cleanly when either or both are missing.
 */
export function formatReviewerLabel(
  provider?: string | null,
  account?: string | null,
  fallback = "Reviewer",
): string {
  const rawProvider = (provider ?? "").trim();
  const tool = rawProvider ? (TOOL_NAMES[rawProvider.toLowerCase()] ?? rawProvider) : "";
  const acct = (account ?? "").trim();

  if (tool && acct) {
    if (tool.toLowerCase() === acct.toLowerCase()) return tool;
    return `${tool} (${acct})`;
  }
  if (tool) return tool;
  if (acct) return acct;
  return fallback;
}
