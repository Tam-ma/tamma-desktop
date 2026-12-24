/**
 * Pure status normalization and presentation helpers for CLI provider instances,
 * modeled on T3 Code's `providerStatus.ts`.
 */
import { arr, b, n, obj, s, sOrNull } from "../../../ipc/daemon-ops";
import { canonicalDriverKind, getDriverMeta, isSupportedCliDriver } from "./providerDriverMeta";
import { i18n } from "../../../i18n/i18n.svelte";

export type ProviderAuthState = "authenticated" | "required" | "not_needed" | "unknown";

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
  readonly loginCommand: readonly string[] | null;
  readonly checkedAtMs: number;
}

export interface ProviderInstance {
  readonly instanceId: string;
  readonly driver: string;
  readonly displayName: string;
  readonly accountHome?: "system" | "isolated";
  readonly account: string;
  readonly plan: string;
  readonly enabled: boolean;
  readonly accentColor: string | null;
  readonly binaryPath: string | null;
  readonly models: readonly string[];
  readonly state: string;
  readonly generation: number | null;
}

export const PROVIDER_STATUS_DOT_CLASS: Record<ProviderStatusKey, string> = {
  ready: "bg-ok",
  warning: "bg-warn",
  error: "bg-danger",
  disabled: "bg-faint/50",
  neutral: "bg-muted",
};

const VALID_AUTH_STATES: readonly ProviderAuthState[] = ["authenticated", "required", "not_needed", "unknown"];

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
    binaryName: s(o["binary_name"]) || getDriverMeta(driver)?.defaultBinary || driver,
    binaryPath: sOrNull(o["binary_path"]),
    installed: b(o["installed"]),
    version: sOrNull(o["version"]),
    authState,
    authMethod: sOrNull(o["auth_method"]),
    authEmail: sOrNull(o["auth_email"]),
    authDetail: s(o["auth_detail"]),
    loginCommand: loginRaw.length > 0 ? loginRaw : null,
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
  const driverRaw = s(o["driver"]);
  if (!driverRaw || !isSupportedCliDriver(driverRaw)) return null;
  const driver = canonicalDriverKind(driverRaw) ?? driverRaw;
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
    accountHome: o["account_home"] === "isolated" ? "isolated" : "system",
    account: s(o["account"]).trim(),
    plan: s(o["plan"]).trim(),
    enabled,
    accentColor: normalizeAccentColor(sOrNull(o["accent_color"])),
    binaryPath: sOrNull(cfg["binary"]) ?? sOrNull(o["binary_path"]),
    models,
    state: s(o["state"], "active"),
    generation,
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
  if (detection.authState === "required") return "warning";
  if (detection.authState === "authenticated" || detection.authState === "not_needed") return "ready";
  return "neutral";
}

export function getProviderSummary(
  instance: Pick<ProviderInstance, "enabled" | "driver">,
  detection: ProviderDetection | undefined,
): { readonly headline: string; readonly detail: string | null } {
  if (!instance.enabled) {
    return {
      headline: i18n.t("providers.status.disabled"),
      detail: i18n.t("providers.status.disabledDetail"),
    };
  }
  if (!detection) {
    return {
      headline: i18n.t("providers.status.checking"),
      detail: null,
    };
  }
  if (!detection.installed) {
    return {
      headline: i18n.t("discovery.missing"),
      detail: detection.authDetail || i18n.t("providers.status.missingDetail", { binary: i18n.ltr(detection.binaryName) }),
    };
  }
  if (detection.authState === "required") {
    return {
      headline: i18n.t("providers.status.signedOut"),
      detail: detection.authDetail || i18n.t("providers.status.signedOutDetail"),
    };
  }
  if (detection.authState === "authenticated") {
    const headline = detection.authEmail
      ? i18n.t("providers.status.signedInAs", { account: i18n.ltr(detection.authEmail) })
      : detection.authMethod
        ? i18n.t("providers.status.signedInVia", { method: detection.authMethod })
        : i18n.t("providerSetup.auth.authenticated");
    return {
      headline,
      detail: null,
    };
  }
  return {
    headline: i18n.t("providers.status.unchecked"),
    detail: detection.authDetail || null,
  };
}

export function formatRelativeChecked(checkedAtMs: number | null, nowMs = Date.now()): string | null {
  if (checkedAtMs === null || !Number.isFinite(checkedAtMs) || checkedAtMs <= 0) return null;
  const elapsedSec = Math.max(0, Math.floor((nowMs - checkedAtMs) / 1000));
  if (elapsedSec < 10) return i18n.t("providers.checked.now");
  if (elapsedSec < 60) return i18n.t("providers.checked.seconds", { count: elapsedSec });
  const mins = Math.floor(elapsedSec / 60);
  if (mins < 60) return i18n.t("providers.checked.minutes", { count: mins });
  const hrs = Math.floor(mins / 60);
  return i18n.t("providers.checked.hours", { count: hrs });
}
