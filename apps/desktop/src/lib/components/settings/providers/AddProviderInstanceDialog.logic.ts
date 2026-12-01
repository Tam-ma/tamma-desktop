/**
 * Pure step navigation and draft helpers for AddProviderInstanceDialog,
 * modeled on T3 Code's `AddProviderInstanceDialog.logic.ts`.
 */
import type { AccountHome } from "../../../ipc/daemon-ops";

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
 * Matches the backend rule in `account_folder.rs`, which refuses a second one.
 */
export function normalFolderOwner(
  accounts: readonly FolderAccount[],
  driver: string,
  exceptInstanceId?: string,
): FolderAccount | null {
  const tool = systemTool(driver);
  return accounts.find((a) =>
    a.instanceId.toLowerCase() !== exceptInstanceId?.toLowerCase()
    && (a.accountHome ?? "system") === "system"
    && systemTool(a.driver) === tool) ?? null;
}

export const ACCOUNT_FOLDER_FALLBACK = "Something went wrong adding this account. Try again, or choose a different folder.";

const RAW_RPC = /^Tamma reported an error -?\d+:\s*/;
const IN_USE = /Account folder already used by\s+(\S+)/;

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
  const inUse = IN_USE.exec(error.message);
  if (inUse) {
    const id = inUse[1]!.toLowerCase();
    const other = accounts.find((a) => a.instanceId.toLowerCase() === id);
    const who = other ? `Your other ${toolName} account (${other.displayName})` : `Another ${toolName} account`;
    const where = other?.accountFolder ? ` (${other.accountFolder})` : "";
    if (!other || (other.accountHome ?? "system") === "system") {
      return `${who} already uses the normal ${toolName} folder${where}. Choose 'Separate account' to sign in fresh, or pick another existing ${toolName} folder.`;
    }
    return `${who} already uses this folder${where}. Choose 'Separate account' to sign in fresh, or pick a different folder.`;
  }
  if (RAW_RPC.test(error.message)) {
    const detail = error.message.replace(RAW_RPC, "");
    // The backend's own folder guidance is already written for people.
    if (/^(Choose |This tool |This agent )/.test(detail)) return detail;
    console.warn("[providers] account folder request failed", error.code, error.message);
    return fallback;
  }
  if (/-\d{5}\b/.test(error.message)) {
    console.warn("[providers] account folder request failed", error.code, error.message);
    return fallback;
  }
  return error.message;
}
