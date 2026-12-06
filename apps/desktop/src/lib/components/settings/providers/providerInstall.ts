/**
 * The Install button's plan (`provider.cli.install.plan`): the provider's official install
 * command for this computer, exactly what Tamma would start, and how the automation dial
 * decides it (action `provider.cli.install`). The command always shows before anything runs.
 */
import { arr, obj } from "../../../ipc/daemon-ops";

/** How the dial decides: run on the click, ask the person to confirm, or refuse. */
export type InstallDecision = "run" | "ask" | "refuse";

export interface InstallPlan {
  readonly driver: string;
  /** The command as the provider documents it. */
  readonly command: string;
  /** Exactly what Tamma starts (empty while something it needs is missing). */
  readonly argv: readonly string[];
  readonly docsUrl: string | null;
  readonly termsUrl: string | null;
  /** Something the install needs first: `npm` (Node.js). */
  readonly missing: "npm" | null;
  /** Tamma runs as an administrator, so the installer would too. */
  readonly elevated: boolean;
  /** Installing is accepting the provider's terms: the person always confirms. */
  readonly termsOnInstall: boolean;
  readonly decision: InstallDecision;
}

const https = (v: unknown): string | null => (typeof v === "string" && v.startsWith("https://") ? v : null);

export function normalizeInstallPlan(raw: unknown): InstallPlan | null {
  const o = obj(raw);
  const command = typeof o["command"] === "string" ? o["command"] : "";
  const driver = typeof o["driver"] === "string" ? o["driver"] : "";
  if (!command || !driver) return null;
  const decision = obj(o["governance"])["decision"];
  return {
    driver,
    command,
    argv: arr(o["argv"]).filter((a): a is string => typeof a === "string"),
    docsUrl: https(o["docs_url"]),
    termsUrl: https(o["terms_url"]),
    missing: o["missing"] === "npm" ? "npm" : null,
    elevated: o["elevated"] === true,
    termsOnInstall: o["terms_on_install"] === true,
    // An unknown answer is treated as the strictest one that still lets the person act.
    decision: decision === "run" || decision === "refuse" ? decision : "ask",
  };
}

/** Whether the person confirms in a panel before it starts (otherwise the click starts it). */
export function needsConfirmation(plan: InstallPlan): boolean {
  return plan.decision === "ask" || plan.termsOnInstall || plan.elevated;
}

/** What `provider.cli.install` is sent once the person has seen the command. */
export function installRequest(
  plan: InstallPlan,
  confirmed: boolean,
  allowElevation: boolean,
): { op: "provider_cli_install"; driver: string; confirmed: boolean; allow_elevation: boolean; rows: number; cols: number } {
  return {
    op: "provider_cli_install",
    driver: plan.driver,
    confirmed,
    allow_elevation: plan.elevated && allowElevation,
    rows: 22,
    cols: 88,
  };
}
