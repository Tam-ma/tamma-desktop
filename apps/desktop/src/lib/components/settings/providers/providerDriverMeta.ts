/**
 * Metadata for supported local CLI subscription providers.
 *
 * Tamma Desktop runs agents through the user's own CLI subscriptions and never
 * collects or manages API keys here.
 */
import { i18n } from "../../../i18n/i18n.svelte";

export type ProviderDriverKind =
  | "claudeAgent"
  | "codex"
  | "gemini"
  | "cursor"
  | "opencode"
  | "pi"
  | "antigravity";

export interface ProviderDriverMeta {
  readonly driverKind: ProviderDriverKind;
  readonly label: string;
  readonly shortLabel: string;
  readonly featured: boolean;
  readonly defaultBinary: string;
  readonly loginCommandDisplay: string;
  readonly profileEnvVar: string | null;
  readonly summary: string;
  readonly customModelPlaceholder: string;
  readonly docsUrl: string;
  readonly defaultAccent: string;
}

export const ALL_CLI_DRIVERS: readonly ProviderDriverMeta[] = [
  {
    driverKind: "claudeAgent",
    label: "Claude Code",
    shortLabel: "Claude",
    featured: true,
    defaultBinary: "claude",
    loginCommandDisplay: "claude auth login",
    profileEnvVar: "CLAUDE_CONFIG_DIR",
    get summary() {
      return i18n.t("providers.driver.claudeAgent.summary");
    },
    customModelPlaceholder: "claude-sonnet-4-6",
    docsUrl: "https://docs.anthropic.com/en/docs/claude-code",
    defaultAccent: "#d97757",
  },
  {
    driverKind: "codex",
    label: "Codex",
    shortLabel: "Codex",
    featured: true,
    defaultBinary: "codex",
    loginCommandDisplay: "codex login",
    profileEnvVar: "CODEX_HOME",
    get summary() {
      return i18n.t("providers.driver.codex.summary");
    },
    customModelPlaceholder: "gpt-5.4",
    docsUrl: "https://github.com/openai/codex",
    defaultAccent: "#10a37f",
  },
  {
    driverKind: "gemini",
    label: "Gemini CLI",
    shortLabel: "Gemini",
    featured: true,
    defaultBinary: "gemini",
    loginCommandDisplay: "gemini",
    profileEnvVar: "GEMINI_HOME",
    get summary() {
      return i18n.t("providers.driver.gemini.summary");
    },
    customModelPlaceholder: "gemini-2.5-pro",
    docsUrl: "https://github.com/google-gemini/gemini-cli",
    defaultAccent: "#4285f4",
  },
  {
    driverKind: "cursor",
    label: "Cursor Agent",
    shortLabel: "Cursor",
    featured: true,
    defaultBinary: "cursor-agent",
    loginCommandDisplay: "cursor-agent login",
    profileEnvVar: null,
    get summary() {
      return i18n.t("providers.driver.cursor.summary");
    },
    customModelPlaceholder: "claude-sonnet-4-6",
    docsUrl: "https://docs.cursor.com/cli/overview",
    defaultAccent: "#8b5cf6",
  },
  {
    driverKind: "opencode",
    label: "OpenCode",
    shortLabel: "OpenCode",
    featured: true,
    defaultBinary: "opencode",
    loginCommandDisplay: "opencode auth login",
    profileEnvVar: null,
    get summary() {
      return i18n.t("providers.driver.opencode.summary");
    },
    customModelPlaceholder: "anthropic/claude-sonnet-4-6",
    docsUrl: "https://opencode.ai/docs",
    defaultAccent: "#06b6d4",
  },
  {
    driverKind: "pi",
    label: "Pi",
    shortLabel: "Pi",
    featured: false,
    defaultBinary: "pi",
    loginCommandDisplay: "pi",
    profileEnvVar: null,
    get summary() {
      return i18n.t("providers.driver.pi.summary");
    },
    customModelPlaceholder: "anthropic/claude-sonnet-4-6",
    docsUrl: "https://github.com/badlogic/pi-mono",
    defaultAccent: "#ec4899",
  },
  {
    driverKind: "antigravity",
    label: "Antigravity",
    shortLabel: "Antigravity",
    featured: false,
    defaultBinary: "agy",
    loginCommandDisplay: "agy acp --login",
    profileEnvVar: "GEMINI_HOME",
    get summary() {
      return i18n.t("providers.driver.antigravity.summary");
    },
    customModelPlaceholder: "gemini-2.5-pro",
    docsUrl: "https://antigravity.google",
    defaultAccent: "#f59e0b",
  },
];

export const FEATURED_DRIVERS: readonly ProviderDriverMeta[] = ALL_CLI_DRIVERS.filter((d) => d.featured);
export const MORE_DRIVERS: readonly ProviderDriverMeta[] = ALL_CLI_DRIVERS.filter((d) => !d.featured);

const BY_KIND = new Map<string, ProviderDriverMeta>(ALL_CLI_DRIVERS.map((d) => [d.driverKind, d]));

export function canonicalDriverKind(raw: string): ProviderDriverKind | null {
  const trimmed = raw.trim();
  if (trimmed === "claude") return "claudeAgent";
  return BY_KIND.has(trimmed) ? (trimmed as ProviderDriverKind) : null;
}

export function getDriverMeta(driver: string): ProviderDriverMeta | undefined {
  const canonical = canonicalDriverKind(driver);
  return canonical ? BY_KIND.get(canonical) : undefined;
}

export function isSupportedCliDriver(driver: string): boolean {
  return canonicalDriverKind(driver) !== null;
}

export const ACCENT_COLOR_PRESETS: readonly string[] = [
  "#d97757",
  "#10a37f",
  "#4285f4",
  "#8b5cf6",
  "#06b6d4",
  "#f59e0b",
  "#ec4899",
  "#ef4444",
];
