/**
 * Pure step navigation and draft helpers for AddProviderInstanceDialog,
 * modeled on T3 Code's `AddProviderInstanceDialog.logic.ts`.
 */

/** The wizard's steps, as catalog keys (translate with `i18n.t`). */
export const ADD_PROVIDER_WIZARD_STEPS = ["providers.add.step.provider", "providers.add.step.setup", "providers.add.step.signIn"] as const;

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
