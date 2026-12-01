/**
 * Pure step navigation and draft helpers for AddProviderInstanceDialog,
 * modeled on T3 Code's `AddProviderInstanceDialog.logic.ts`.
 */
import type { AccountHome } from "../../../ipc/daemon-ops";
import { getDriverMeta } from "./providerDriverMeta";

export const ADD_PROVIDER_WIZARD_STEPS = ["Provider", "Setup & Identity", "Sign in"] as const;

export type WizardNavigation =
  | { readonly kind: "navigate"; readonly step: number }
  | { readonly kind: "blocked"; readonly step: number; readonly error: string };

export interface ProviderIdentityDraft {
  readonly label: string;
  readonly accentColor: string;
  readonly instanceIdOverride: string | null;
  readonly binaryPath: string;
}

export function defaultIdentityDraft(defaultLabel: string): ProviderIdentityDraft {
  return {
    label: defaultLabel,
    accentColor: "",
    instanceIdOverride: null,
    binaryPath: "",
  };
}

export function getProviderIdentityDraft(
  drafts: Readonly<Record<string, ProviderIdentityDraft>>,
  driver: string,
  defaultLabel: string,
): ProviderIdentityDraft {
  return drafts[driver] ?? defaultIdentityDraft(defaultLabel);
}

export function updateProviderIdentityDraft(
  drafts: Readonly<Record<string, ProviderIdentityDraft>>,
  driver: string,
  defaultLabel: string,
  update: Partial<ProviderIdentityDraft>,
): Record<string, ProviderIdentityDraft> {
  return {
    ...drafts,
    [driver]: { ...getProviderIdentityDraft(drafts, driver, defaultLabel), ...update },
  };
}

export function resolveWizardNavigation(
  currentStep: number,
  requestedStep: number,
  validation: {
    readonly instanceIdError: string | null;
    readonly createdInstanceId: string | null;
  },
): WizardNavigation {
  const lastStep = ADD_PROVIDER_WIZARD_STEPS.length - 1;
  const targetStep = Math.max(0, Math.min(lastStep, requestedStep));

  // Once the instance is created on step 2 (Sign in), stay on Sign in until Finish.
  if (validation.createdInstanceId !== null && targetStep < lastStep) {
    return { kind: "navigate", step: lastStep };
  }

  // Advancing past Setup & Identity (step 1) requires a valid instance ID.
  if (currentStep <= 1 && targetStep > 1 && validation.instanceIdError !== null) {
    return {
      kind: "blocked",
      step: 1,
      error: validation.instanceIdError,
    };
  }

  return { kind: "navigate", step: targetStep };
}

/** Minimal account shape the folder helpers need. */
export interface FolderAccount {
  readonly instanceId: string;
  readonly driver: string;
  readonly displayName: string;
  readonly accountHome?: AccountHome;
  readonly accountFolder?: string;
  readonly accountFolderSource?: string;
}

const REGISTRY_SYSTEM_TOOL: Readonly<Record<string, string>> = {
  "claude-acp": "claudeAgent",
  "codex-acp": "codex",
  "antigravity-acp": "antigravity",
  "pi-acp": "pi",
  "opencode-v2": "opencode",
};

/** Mirrors `DriverKind::system_tool` so registry adapters share the native tool's normal folder. */
export function systemTool(driver: string): string {
  if (driver.startsWith("acpRegistry:")) {
    const id = driver.slice("acpRegistry:".length);
    return REGISTRY_SYSTEM_TOOL[id] ?? id;
  }
  return driver;
}

/**
 * The existing account that already signs in through this tool's normal folder, if any.
 * Matches the backend rule in `account_folder.rs`, which refuses a second one for
 * subscription accounts.
 */
export function normalFolderOwner(
  accounts: readonly FolderAccount[],
  driver: string,
  exceptInstanceId?: string,
  billing: string = "subscription",
): FolderAccount | null {
  if (billing !== "subscription") return null;
  const tool = systemTool(driver);
  return accounts.find((a) =>
    a.instanceId.toLowerCase() !== exceptInstanceId?.toLowerCase()
    && (a.accountHome ?? "system") === "system"
    && systemTool(a.driver) === tool) ?? null;
}

/**
 * The folder "Normal sign-in" uses for this tool, as the backend resolved it: always the tool's
 * own default, unless a session-wide XDG folder redirects it (then `source` names it).
 */
export function normalFolderFor(
  accounts: readonly FolderAccount[],
  driver: string,
  normalFolders: Readonly<Record<string, { folder: string; source: string | null }>>,
): { folder: string; source: string | null } | null {
  const known = normalFolders[driver] ?? normalFolders[systemTool(driver)];
  if (known) return known;
  const owner = normalFolderOwner(accounts, driver);
  return owner?.accountFolder ? { folder: owner.accountFolder, source: owner.accountFolderSource ?? null } : null;
}

/** Tool account-folder variables and the tool each belongs to (the wizard's driver ids). */
export const TOOL_FOLDER_DRIVERS: Readonly<Record<string, { driver: string; name: string }>> = {
  CLAUDE_CONFIG_DIR: { driver: "claudeAgent", name: "Claude" },
  CODEX_HOME: { driver: "codex", name: "Codex" },
  CURSOR_CONFIG_DIR: { driver: "cursor", name: "Cursor" },
  PI_CODING_AGENT_DIR: { driver: "pi", name: "Pi" },
  GEMINI_HOME: { driver: "gemini", name: "Gemini" },
  KIMI_CODE_HOME: { driver: "acpRegistry:kimi-code", name: "Kimi Code" },
  KIMI_SHARE_DIR: { driver: "acpRegistry:kimi", name: "Kimi" },
  QWEN_HOME: { driver: "acpRegistry:qwen-code", name: "Qwen Code" },
  GOOSE_PATH_ROOT: { driver: "acpRegistry:goose", name: "Goose" },
};

export const ACCOUNT_FOLDER_FALLBACK = "Something went wrong adding this account. Try again, or choose a different folder.";

const RAW_RPC = /^Tamma reported an error -?\d+:\s*/;
const RETIRED_ID = /provider instance `([^`]+)` was removed and its id is retired/;
const IN_USE = /Account folder already used by\s+(\S+)/;
// The backend's own folder guidance that is already written for people.
const PLAIN_ADVICE = /^(Choose |This tool |This agent |Account folder must not traverse a symbolic link|[A-Z_]+ must contain an absolute folder path)/;

/**
 * Turn an add/change-folder failure into plain English. Internal codes and text never reach
 * the screen; the details go to the log instead.
 */
export function accountFolderErrorMessage(
  error: { readonly code: string; readonly message: string },
  toolName: string,
  accounts: readonly FolderAccount[],
  fallback: string = ACCOUNT_FOLDER_FALLBACK,
): string {
  const retired = RETIRED_ID.exec(error.message);
  if (retired) {
    // Removed accounts keep their id for now; reusing it is coming with account history.
    return `An account you removed used this name. For now, give the new account a different name, for example ${retired[1]!.toLowerCase()}-2. Reusing removed names is coming in the next update.`;
  }
  const inUse = IN_USE.exec(error.message);
  if (inUse) {
    const id = inUse[1]!.toLowerCase();
    const other = accounts.find((a) => a.instanceId.toLowerCase() === id);
    const next = "Choose 'Separate account' to sign in fresh, or pick a different folder.";
    if (!other) return `This folder is already used by another account. ${next}`;
    // Name the other account's own tool: a custom folder can collide across tools.
    const otherTool = getDriverMeta(other.driver)?.shortLabel ?? toolName;
    const folder = other.accountFolder ?? "This folder";
    return `${folder} is already used by your ${otherTool} account '${other.displayName}'. ${next}`;
  }
  if (RAW_RPC.test(error.message)) {
    const detail = error.message.replace(RAW_RPC, "");
    if (PLAIN_ADVICE.test(detail)) return detail;
    console.warn("[providers] account folder request failed", error.code, error.message);
    return fallback;
  }
  if (/-\d{5}\b/.test(error.message)) {
    console.warn("[providers] account folder request failed", error.code, error.message);
    return fallback;
  }
  return error.message;
}
