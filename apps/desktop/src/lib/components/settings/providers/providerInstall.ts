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
  /** Exactly what Tamma starts, shown beside the command (empty while npm is missing). */
  readonly argv: readonly string[];
  /** The provider's page that shows the command. */
  readonly docsUrl: string | null;
  readonly termsUrl: string | null;
  /** The install runs npm: a failure is npm's, and the message says what to look for. */
  readonly npm: boolean;
  /** Something the install needs first: `npm` (Node.js), a newer Node.js, or `/bin/bash`. */
  readonly missing: "npm" | "node_too_old" | "bash" | null;
  /** With `node_too_old`: the version the provider needs, and the one found (null: unreadable). */
  readonly node: { readonly required: string; readonly found: string | null } | null;
  /** Tamma runs as an administrator, so the installer would too. */
  readonly elevated: boolean;
  /** Installing is accepting the provider's terms: the person always confirms. */
  readonly termsOnInstall: boolean;
  /** True when Tamma can directly download, verify checksum, and install the official binary. */
  readonly directSupported: boolean;
  readonly decision: InstallDecision;
}

const https = (v: unknown): string | null => (typeof v === "string" && v.startsWith("https://") ? v : null);

export function normalizeInstallPlan(raw: unknown): InstallPlan | null {
  const o = obj(raw);
  const command = typeof o["command"] === "string" ? o["command"] : "";
  const driver = typeof o["driver"] === "string" ? o["driver"] : "";
  if (!command || !driver) return null;
  const decision = obj(o["governance"])["decision"];
  const missing = o["missing"] === "npm" || o["missing"] === "node_too_old" || o["missing"] === "bash" ? o["missing"] : null;
  return {
    driver,
    command,
    argv: arr(o["argv"]).filter((a): a is string => typeof a === "string"),
    docsUrl: https(o["docs_url"]),
    termsUrl: https(o["terms_url"]),
    npm: o["npm"] === true,
    missing,
    node: missing === "node_too_old" ? normalizeNode(o["node"]) : null,
    elevated: o["elevated"] === true,
    termsOnInstall: o["terms_on_install"] === true,
    directSupported: o["direct_supported"] === true,
    // An unknown answer is treated as the strictest one that still lets the person act.
    decision: decision === "run" || decision === "refuse" ? decision : "ask",
  };
}

function normalizeNode(raw: unknown): { required: string; found: string | null } {
  const n = obj(raw);
  return {
    required: typeof n["required"] === "string" ? n["required"] : "",
    found: typeof n["found"] === "string" ? n["found"] : null,
  };
}

/** `argv` as one line, each argument with spaces or quotes in double quotes, as a shell shows it. */
export function argvLine(argv: readonly string[]): string {
  return argv.map((a) => (a === "" || /[\s"]/.test(a) ? `"${a.replaceAll('"', '\\"')}"` : a)).join(" ");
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

/** What `provider.cli.install.direct` is sent for checksum-verified direct install. */
export function directInstallRequest(
  plan: InstallPlan,
  confirmed: boolean,
  allowElevation: boolean,
): { op: "provider_cli_install_direct"; driver: string; confirmed: boolean; allow_elevation: boolean } {
  return {
    op: "provider_cli_install_direct",
    driver: plan.driver,
    confirmed,
    allow_elevation: plan.elevated && allowElevation,
  };
}
