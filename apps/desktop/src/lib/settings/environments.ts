/**
 * Settings → Automation → Environments: labels for the environment access floor.
 *
 * Each target Tamma can reach (a connector account, an SSH host, a kube context or a
 * database) gets an environment and two profile flags. Anything without a label counts as
 * prod. The labels live in Tamma's own state, so agents can't change them.
 */
import { arr, b, obj, s } from "../ipc/daemon-ops";

export const ENVIRONMENTS = ["local", "dev", "qa", "staging", "prod"] as const;
export type Environment = (typeof ENVIRONMENTS)[number];

export const TARGET_KINDS = ["connector", "ssh", "kube", "db"] as const;
export type TargetKind = (typeof TARGET_KINDS)[number];

export interface EnvTarget {
  kind: TargetKind;
  name: string;
  /** Plain context such as a connector's kind and host (never a login). */
  detail: string;
  labeled: boolean;
  environment: Environment;
  read_only_role: boolean;
  redacting: boolean;
}

/** The label wire shape (`governance_environments_set`). */
export interface EnvLabelWire {
  kind: TargetKind;
  name: string;
  environment: Environment;
  read_only_role: boolean;
  redacting: boolean;
}

const isEnv = (v: string): v is Environment => (ENVIRONMENTS as readonly string[]).includes(v);
const isKind = (v: string): v is TargetKind => (TARGET_KINDS as readonly string[]).includes(v);

/** Reads `governance.environments.list` defensively. Unknown environments read as prod. */
export function parseTargets(raw: unknown): EnvTarget[] {
  const out: EnvTarget[] = [];
  for (const row of arr(obj(raw)["targets"])) {
    const r = obj(row);
    const kind = s(r["kind"]);
    const name = s(r["name"]).trim();
    if (!isKind(kind) || !name) continue;
    const env = s(r["environment"]);
    out.push({
      kind,
      name,
      detail: s(r["detail"]),
      labeled: b(r["labeled"]),
      environment: isEnv(env) ? env : "prod",
      read_only_role: b(r["read_only_role"]),
      redacting: b(r["redacting"]),
    });
  }
  return out;
}

/** The labels to save: every target the person has labeled. */
export function toLabels(targets: readonly EnvTarget[]): EnvLabelWire[] {
  return targets
    .filter((t) => t.labeled)
    .map(({ kind, name, environment, read_only_role, redacting }) => ({ kind, name, environment, read_only_role, redacting }));
}

/** Adds a database by name (host or file path), labeled as prod until changed. */
export function addDatabase(targets: readonly EnvTarget[], name: string): EnvTarget[] {
  const n = name.trim();
  if (!n || n.length > 256) return [...targets];
  if (targets.some((t) => t.kind === "db" && t.name.toLowerCase() === n.toLowerCase())) return [...targets];
  return [...targets, { kind: "db", name: n, detail: "", labeled: true, environment: "prod", read_only_role: false, redacting: false }];
}
