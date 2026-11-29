/**
 * RN token emission (DESIGN-SYSTEM §2.2). Workflow-state and account-accent
 * colours are product-fixed and never adopt Material You.
 */

export const tammaTheme = {
  colors: {
    background: "#0b0d10",
    foreground: "#fafbfc",
    card: "#14171c",
    border: "#2a2f37",
    muted: "#9aa3ad",
    primary: "#6ea8fe",
    primaryForeground: "#0b0d10",
    destructive: "#f47174",
    warning: "#f5b14c",
    success: "#4cc38a",
    info: "#6ea8fe",
    codeBackground: "#101318",
    stateRunning: "#4cc38a",
    stateSuspended: "#9aa3ad",
    stateWaitingInput: "#f5b14c",
    stateEscalated: "#f47174",
    stateDone: "#6ea8fe",
    stateError: "#f47174",
    stateUnknown: "#6b7380",
    account1: "#d97757",
    account2: "#4cc38a",
    account3: "#b38cff",
    account4: "#f5b14c",
    account5: "#5cc8e6",
    account6: "#ff8fb1",
    account7: "#c4d36a",
    account8: "#9aa3ad",
    dotGreen: "#4cc38a",
    dotBlue: "#6ea8fe",
    dotAmber: "#f5b14c",
    dotGray: "#6b7380",
    dotRed: "#f47174",
    diffAdd: "#12301f",
    diffDel: "#3a1618",
  },
  spacing: { xs: 4, sm: 8, md: 12, lg: 16, xl: 24, xxl: 32 },
  radius: { sm: 6, md: 10, lg: 14, pill: 999 },
  type: { xs: 12, sm: 13, md: 14, lg: 16, xl: 20, xxl: 28 },
  motion: { micro: 80, standard: 160, large: 320 },
  touch: { minTarget: 44 },
} as const;

export type ColorToken = keyof typeof tammaTheme.colors;

export function color(token: string): string {
  return (tammaTheme.colors as Record<string, string>)[token] ?? tammaTheme.colors.stateUnknown;
}

export const MONO_FONT = "Menlo";
