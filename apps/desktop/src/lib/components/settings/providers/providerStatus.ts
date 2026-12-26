import type { AccountHome } from "../../../ipc/daemon-ops";
import { i18n } from "../../../i18n/i18n.svelte";
/**
 * Pure status normalization and presentation helpers for CLI provider instances,
 * modeled on T3 Code's `providerStatus.ts`.
 */
import { arr, b, n, obj, s, sOrNull } from "../../../ipc/daemon-ops";
import { canonicalDriverKind, registryLabel, getDriverMeta } from "./providerDriverMeta";
import { normalizeEnvironment, type AccountEnvRow } from "./accountEnvironment";

/** `cannot_run`: the account's setup can't run with the installed tool (see `authReason`). */
export type ProviderAuthState = "authenticated" | "required" | "not_needed" | "unknown" | "cannot_run";

export type ProviderStatusKey = "ready" | "warning" | "error" | "disabled" | "neutral";

export interface ProviderDetection {
  readonly driver: string;
  readonly binaryName: string;
  readonly binaryPath: string | null;
  readonly installed: boolean;
  readonly version: string | null;
  readonly authState: ProviderAuthState;
  readonly authMethod: string | null;
  readonly authEmail: string | null;
  readonly authDetail: string;
  /** Stable reason code for `cannot_run` (e.g. `agy_sign_in_unconfirmed`). */
  readonly authReason?: string | null;
  /** `code`: signs in with the code from the Google page (separate Antigravity accounts). */
  readonly loginFlow?: "code" | null;
  /** Not signed in, but the account's Environment has a saved API key its turns use. */
  readonly usesApiKey?: boolean;
  readonly loginCommand: readonly string[] | null;
  /** Not found, but its desktop app is installed (Antigravity's app has no `agy`). */
  readonly appInstalled?: boolean;
  /** Another app's private copy, chosen by hand: it may disappear when that app updates. */
  readonly otherAppCopy?: boolean;
  readonly checkedAtMs: number;
}

export interface ProviderInstance {
  readonly instanceId: string;
  readonly driver: string;
  readonly displayName: string;
  readonly profileEnvVar?: string | null;
  readonly accountHome?: AccountHome;
  readonly accountFolder?: string;
  /** Session variable (e.g. XDG_CONFIG_HOME) that redirects a Normal sign-in folder. */
  readonly accountFolderSource?: string;
  readonly account: string;
  readonly plan: string;
  readonly enabled: boolean;
  readonly accentColor: string | null;
  readonly binaryPath: string | null;
  readonly models: readonly string[];
  readonly defaultModel?: string;
  readonly discoveredAtMs?: number;
  readonly catalogBuiltin?: boolean;
  readonly discoveryError?: string;
  readonly customModels?: readonly string[];
  readonly state: string;
  readonly generation: number | null;
  /** The agent's variables: plain values, and secret ones only as names (never a value). */
  readonly environment?: readonly AccountEnvRow[];
}

export const PROVIDER_STATUS_DOT_CLASS: Record<ProviderStatusKey, string> = {
  ready: "bg-ok",
  warning: "bg-warn",
  error: "bg-danger",
  disabled: "bg-faint/50",
  neutral: "bg-muted",
};

const VALID_AUTH_STATES: readonly ProviderAuthState[] = ["authenticated", "required", "not_needed", "unknown", "cannot_run"];

/** Why an account can't run, in the person's language: a known code, else a general sentence. */
export function cannotRunReason(code: string | null | undefined): string {
  switch (code) {
    case "agy_sign_in_unconfirmed":
      return i18n.t("provider.cannotRun.agy_sign_in_unconfirmed");
    case "multiline_through_batch_shim":
      return i18n.t("provider.cannotRun.multiline_through_batch_shim");
    case "billing_past_due":
      return i18n.t("provider.cannotRun.billing_past_due");
    case "subscription_unusable":
      return i18n.t("provider.cannotRun.subscription_unusable");
    case "claude_code_outdated":
      return i18n.t("provider.cannotRun.claude_code_outdated");
    case "claude_code_managed":
      return i18n.t("provider.cannotRun.claude_code_managed");
    case "claude_code_no_answer":
      return i18n.t("provider.cannotRun.claude_code_no_answer");
    case "claude_code_did_not_ask":
      return i18n.t("provider.cannotRun.claude_code_did_not_ask");
    default:
      return i18n.t("provider.cannotRun.other");
  }
}

/** The reason code for an account that must sign in again (it can, here, unlike other stops). */
export const SIGN_IN_AGAIN = "agy_sign_in_unconfirmed";

/** Whether signing in here is off: the account can't run, and signing in wouldn't help. */
export function signInBlocked(state: string | null | undefined, code: string | null | undefined): boolean {
  return state === "cannot_run" && code !== SIGN_IN_AGAIN;
}

export function normalizeAccentColor(value: string | null | undefined): string | null {
  if (!value) return null;
  const trimmed = value.trim();
  return /^#[\da-f]{6}$/i.test(trimmed) ? trimmed.toLowerCase() : null;
}

export function normalizeDetection(raw: unknown): ProviderDetection | null {
  const o = obj(raw);
  const driverRaw = s(o["driver"]);
  if (!driverRaw) return null;
  const driver = canonicalDriverKind(driverRaw) ?? driverRaw;
  const rawAuth = s(o["auth_state"]);
  const authState: ProviderAuthState = (VALID_AUTH_STATES as readonly string[]).includes(rawAuth)
    ? (rawAuth as ProviderAuthState)
    : "unknown";
  const loginRaw = arr(o["login_command"]).filter((x): x is string => typeof x === "string" && x.length > 0);
  return {
    driver,
    binaryName: s(o["binary_name"]) || getDriverMeta(driver)?.defaultBinary || registryLabel(driver) || driver,
    binaryPath: sOrNull(o["binary_path"]),
    installed: b(o["installed"]),
    version: sOrNull(o["version"]),
    authState,
    authMethod: sOrNull(o["auth_method"]),
    authEmail: sOrNull(o["auth_email"]),
    authDetail: s(o["auth_detail"]),
    authReason: sOrNull(o["auth_reason"]),
    loginFlow: o["login_flow"] === "code" && authState !== "cannot_run" ? "code" : null,
    usesApiKey: authState === "required" && o["uses_api_key"] === true,
    // An account that can't run must never be offered a sign-in command.
    loginCommand: loginRaw.length > 0 && authState !== "cannot_run" ? loginRaw : null,
    appInstalled: o["app_installed"] === true,
    otherAppCopy: o["other_app_copy"] === true,
    checkedAtMs: n(o["checked_at_ms"], Date.now()),
  };
}

/**
 * Normalizes a daemon `provider.account.list` / `register` / `update` item into a CLI provider
 * instance. Drops non-CLI API-key / HTTP-only entries from the Providers settings list.
 */
export function normalizeProviderInstance(raw: unknown): ProviderInstance | null {
  const o = obj(raw);
  const instanceId = s(o["instance_id"]);
  if (!instanceId) return null;
  const driver = canonicalDriverKind(s(o["driver"]));
  if (!driver) return null;
  const cfg = obj(o["config"]);
  const models = arr(o["models"]).filter((m): m is string => typeof m === "string" && m.trim().length > 0);
  const generation = typeof o["config_generation"] === "number"
    ? o["config_generation"]
    : typeof o["generation"] === "number"
      ? o["generation"]
      : null;
  const enabled = typeof o["enabled"] === "boolean" ? o["enabled"] : true;
  return {
    instanceId,
    driver,
    displayName: s(o["display_name"]).trim() || getDriverMeta(driver)?.label || instanceId,
    profileEnvVar: sOrNull(o["profile_env"]),
    accountHome: typeof obj(o["account_home"])["custom"] === "string"
      ? { custom: String(obj(o["account_home"])["custom"]) }
      : o["account_home"] === "isolated" ? "isolated" : "system",
    ...(typeof o["account_folder"] === "string" ? {accountFolder: o["account_folder"]} : {}),
    ...(typeof o["account_folder_source"] === "string" ? {accountFolderSource: o["account_folder_source"]} : {}),
    account: s(o["account"]).trim(),
    plan: s(o["plan"]).trim(),
    enabled,
    accentColor: normalizeAccentColor(sOrNull(o["accent_color"])),
    binaryPath: sOrNull(cfg["binary"]) ?? sOrNull(o["binary_path"]),
    models,
    ...(typeof o["default_model"] === "string" && {defaultModel: o["default_model"]}),
    ...(typeof o["discovered_at_ms"] === "number" && {discoveredAtMs: o["discovered_at_ms"], catalogBuiltin: o["catalog_builtin"] === true}),
    ...(typeof o["discovery_error"] === "string" && {discoveryError: o["discovery_error"]}),
    ...(Array.isArray(o["custom_models"]) ? { customModels: o["custom_models"].filter((m): m is string => typeof m === "string" && models.includes(m)) } : {}),
    state: s(o["state"], "active"),
    generation,
    ...(Array.isArray(o["environment"]) ? { environment: normalizeEnvironment(o["environment"]) } : {}),
  };
}

export function getProviderVersionLabel(version: string | null | undefined): string | null {
  const trimmed = version?.trim();
  if (!trimmed) return null;
  return /^\d/.test(trimmed) ? `v${trimmed}` : trimmed;
}

export function getProviderStatusKey(
  instance: Pick<ProviderInstance, "enabled" | "driver">,
  detection: ProviderDetection | undefined,
): ProviderStatusKey {
  if (!instance.enabled) return "disabled";
  if (!detection) return "neutral";
  if (!detection.installed) return "error";
  if (detection.authState === "required" && detection.usesApiKey) return "ready";
  if (detection.authState === "required" || detection.authState === "cannot_run") return "warning";
  if (detection.authState === "authenticated" || detection.authState === "not_needed") return "ready";
  return "neutral";
}

export function getProviderSummary(
  instance: Pick<ProviderInstance, "enabled" | "driver">,
  detection: ProviderDetection | undefined,
): { readonly headline: string; readonly detail: string | null } {
  if (!instance.enabled) {
    return {
      headline: "Disabled",
      detail: i18n.t("provider.disabledForNewWork"),
    };
  }
  if (!detection) {
    return {
      headline: "Checking status…",
      detail: null,
    };
  }
  if (!detection.installed && detection.appInstalled) {
    return {
      headline: i18n.t("provider.tool.cliMissing", { tool: detection.binaryName }),
      detail: detection.authDetail || null,
    };
  }
  if (!detection.installed) {
    return {
      headline: "Not found",
      detail: detection.authDetail || `\`${detection.binaryName}\` wasn't found on this computer. If it's installed, choose the file.`,
    };
  }
  if (detection.authState === "cannot_run" || detection.authReason === SIGN_IN_AGAIN) {
    return {
      headline: i18n.t("provider.cannotRun"),
      detail: cannotRunReason(detection.authReason),
    };
  }
  if (detection.authState === "required" && detection.usesApiKey) {
    return { headline: i18n.t("provider.usesApiKey"), detail: i18n.t("provider.usesApiKeyDetail") };
  }
  if (detection.authState === "required") {
    return {
      headline: "Not signed in",
      detail: detection.authDetail || "Sign in with the CLI in a terminal below.",
    };
  }
  if (detection.authState === "authenticated") {
    const headline = detection.authEmail
      ? `Signed in as ${detection.authEmail}`
      : detection.authMethod
        ? `Signed in · ${detection.authMethod}`
        : "Signed in";
    return {
      headline,
      detail: null,
    };
  }
  return {
    headline: "Installed · Sign-in unchecked",
    detail: detection.authDetail || null,
  };
}

export function formatRelativeChecked(checkedAtMs: number | null, nowMs = Date.now()): string | null {
  if (checkedAtMs === null || !Number.isFinite(checkedAtMs) || checkedAtMs <= 0) return null;
  const elapsedSec = Math.max(0, Math.floor((nowMs - checkedAtMs) / 1000));
  if (elapsedSec < 10) return "Checked just now";
  if (elapsedSec < 60) return `Checked ${elapsedSec}s ago`;
  const mins = Math.floor(elapsedSec / 60);
  if (mins < 60) return `Checked ${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  return `Checked ${hrs}h ago`;
}
