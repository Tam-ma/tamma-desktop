/**
 * Interactive-control contract (DESIGN-SYSTEM §6.1, D7-4 AC13).
 *
 * Every tappable thing a surface exposes is a `Control`: an explicit
 * accessibility role + label, a ≥ 44 pt touch target, and — when disabled —
 * the honest reason. View-models emit controls; the single `Touchable`
 * component renders them, so the audit over view-models covers the UI.
 */

export const MIN_TOUCH_TARGET = 44;

/** Subset of React Native `AccessibilityRole` used by the app. */
export type A11yRole =
  | "button"
  | "switch"
  | "adjustable"
  | "tab"
  | "link"
  | "checkbox"
  | "radio"
  | "menuitem"
  | "search"
  | "togglebutton";

export interface Control {
  readonly id: string;
  readonly role: A11yRole;
  readonly label: string;
  readonly hint: string | null;
  readonly minTouch: number;
  readonly disabled: boolean;
  readonly disabledReason: string | null;
  readonly destructive: boolean;
  readonly selected: boolean | null;
  readonly checked: boolean | null;
  readonly value: { readonly min: number; readonly max: number; readonly now: number; readonly text: string } | null;
}

export interface ControlOptions {
  readonly hint?: string;
  readonly disabledReason?: string | null;
  readonly destructive?: boolean;
  readonly selected?: boolean;
  readonly checked?: boolean;
  readonly value?: Control["value"];
}

export function control(id: string, role: A11yRole, label: string, options: ControlOptions = {}): Control {
  const disabledReason = options.disabledReason ?? null;
  return Object.freeze({
    id,
    role,
    label,
    hint: options.hint ?? null,
    minTouch: MIN_TOUCH_TARGET,
    disabled: disabledReason !== null,
    disabledReason,
    destructive: options.destructive ?? false,
    selected: options.selected ?? null,
    checked: options.checked ?? null,
    value: options.value ?? null,
  });
}

export interface A11yViolation {
  readonly controlId: string;
  readonly problem: "missing-label" | "touch-target" | "disabled-without-reason" | "toggle-without-state" | "slider-without-value";
}

export function auditControls(controls: readonly Control[]): A11yViolation[] {
  const out: A11yViolation[] = [];
  for (const c of controls) {
    if (c.label.trim().length === 0) out.push({ controlId: c.id, problem: "missing-label" });
    if (c.minTouch < MIN_TOUCH_TARGET) out.push({ controlId: c.id, problem: "touch-target" });
    if (c.disabled && !c.disabledReason) out.push({ controlId: c.id, problem: "disabled-without-reason" });
    if ((c.role === "switch" || c.role === "checkbox") && c.checked === null) out.push({ controlId: c.id, problem: "toggle-without-state" });
    if (c.role === "adjustable" && c.value === null) out.push({ controlId: c.id, problem: "slider-without-value" });
  }
  return out;
}

/** React Native props for a control (consumed by `components/Touchable`). */
export function rnAccessibilityProps(c: Control) {
  return {
    accessible: true,
    accessibilityRole: c.role,
    accessibilityLabel: c.label,
    accessibilityHint: c.disabledReason ?? c.hint ?? undefined,
    accessibilityState: {
      disabled: c.disabled,
      ...(c.selected !== null ? { selected: c.selected } : {}),
      ...(c.checked !== null ? { checked: c.checked } : {}),
    },
    ...(c.value ? { accessibilityValue: c.value } : {}),
  } as const;
}
