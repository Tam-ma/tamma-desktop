/**
 * D9-4 Config Studio, daemon side: the 4-layer catalog (builtin → global →
 * repo → local), per-field provenance badges, validation diagnostics with
 * line numbers, the step-by-step dry-run routing simulator and the Legacy
 * Export v1 importer + re-auth checklist. Normalizers over `config.*`,
 * `provider.routing.simulate` and `import.*`.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";

export const LAYERS = ["builtin", "global", "repo", "local"] as const;
export type Layer = (typeof LAYERS)[number] | "runtime";

export const LAYER_LABEL: Record<Layer, string> = {
  builtin: "Built-in",
  global: "Global",
  repo: "Repo",
  local: "Local",
  runtime: "Runtime",
};

export interface Diagnostic {
  severity: "error" | "warning" | "info";
  code: string;
  path: string;
  message: string;
  layer: Layer | null;
  line: number | null;
}

const asLayer = (v: unknown): Layer | null => (typeof v === "string" && (["builtin", "global", "repo", "local", "runtime"] as string[]).includes(v) ? (v as Layer) : null);

export function normalizeDiagnostics(raw: unknown): Diagnostic[] {
  return arr(raw).map((d) => {
    const o = obj(d);
    const sev = s(o["severity"], "error");
    return {
      severity: sev === "warning" || sev === "info" ? sev : "error",
      code: s(o["code"]),
      path: s(o["path"]),
      message: s(o["message"]),
      layer: asLayer(o["layer"]),
      line: nOrNull(o["line"]),
    };
  });
}

export interface ValidationResult {
  valid: boolean;
  diagnostics: Diagnostic[];
  digest: string;
}

export function normalizeValidation(raw: unknown): ValidationResult {
  const o = obj(raw);
  return { valid: b(o["valid"]), diagnostics: normalizeDiagnostics(o["diagnostics"]), digest: s(o["digest"]) };
}

export interface ResolvedConfig {
  digest: string;
  generation: number;
  valid: boolean;
  layers: Layer[];
  diagnostics: Diagnostic[];
  toml: string | null;
}

export function normalizeResolved(raw: unknown): ResolvedConfig {
  const o = obj(raw);
  return {
    digest: s(o["digest"]),
    generation: n(o["generation"]),
    valid: b(o["valid"]),
    layers: arr(o["layers"]).map(asLayer).filter((l): l is Layer => l !== null),
    diagnostics: normalizeDiagnostics(o["diagnostics"]),
    toml: sOrNull(o["toml"]),
  };
}

export interface Provenance {
  path: string;
  found: boolean;
  winning: Layer | null;
  chain: { layer: Layer; value: string }[];
}

const show = (v: unknown): string => (typeof v === "string" ? v : JSON.stringify(v));

export function normalizeProvenance(raw: unknown): Provenance {
  const o = obj(raw);
  return {
    path: s(o["path"]),
    found: b(o["found"]),
    winning: asLayer(o["winning_layer"]),
    chain: arr(o["chain"])
      .map((c) => {
        const x = obj(c);
        const layer = asLayer(x["layer"]);
        return layer ? { layer, value: show(x["value"]) } : null;
      })
      .filter((c): c is { layer: Layer; value: string } => c !== null),
  };
}

/** Fields shown with provenance badges in Simple mode (dotted catalog keys). */
export const PROVENANCE_FIELDS: readonly { path: string; label: string }[] = [
  { path: "config.autonomy", label: "Autonomy" },
  { path: "config.studio.switching.failoverAtPct", label: "Switch to a different provider at" },
  { path: "config.studio.switching.autoReturnOnRecovery", label: "Return from a different provider" },
  { path: "config.studio.review.minApprovals", label: "Min reviewers" },
  { path: "config.studio.preset", label: "Preset" },
];

/** Diagnostics grouped by line (for the Power TOML gutter). */
export function diagnosticsByLine(diags: readonly Diagnostic[]): Map<number, Diagnostic[]> {
  const out = new Map<number, Diagnostic[]>();
  for (const d of diags) {
    if (d.line === null) continue;
    out.set(d.line, [...(out.get(d.line) ?? []), d]);
  }
  return out;
}

// -- Dry-run routing simulator ----------------------------------------------------

export interface RouteStep {
  position: number;
  account: string;
  model: string;
  tier: string | null;
  eligible: boolean;
  reasons: string[];
  chosen: boolean;
  nextEligibleAt: number | null;
  /** Out of usage (the same state real routing uses), and when it resets when known. */
  exhausted: boolean;
  exhaustedUntil: number | null;
}

export interface RouteSimulation {
  status: "selected" | "switched" | "suspended" | string;
  chainId: string;
  steps: RouteStep[];
  selected: { account: string; model: string } | null;
  suspension: string | null;
  /** The account the work would actually use because a higher-ranked one is out of usage. */
  fallback: { account: string; model: string; insteadOf: string } | null;
}

export function normalizeSimulation(raw: unknown): RouteSimulation {
  const o = obj(raw);
  const sel = obj(o["selected"]);
  const selected = sOrNull(sel["instance_id"]) ? { account: s(sel["instance_id"]), model: s(sel["model"]) } : null;
  return {
    status: s(o["status"], "selected"),
    chainId: s(o["chain_id"]),
    selected,
    suspension: o["suspension"] ? s(obj(o["suspension"])["reason"]) || "suspended" : null,
    fallback: sOrNull(obj(o["fallback"])["instance_id"])
      ? { account: s(obj(o["fallback"])["instance_id"]), model: s(obj(o["fallback"])["model"]), insteadOf: s(obj(o["fallback"])["instead_of"]) }
      : null,
    steps: arr(o["decisions"]).map((d) => {
      const x = obj(d);
      const account = s(x["instance_id"]);
      const model = s(x["model"]);
      const out = arr(x["exclusions"]).map(obj).find((e) => s(e["reason"]) === "quota_exhausted");
      return {
        exhausted: !!out,
        exhaustedUntil: out ? nOrNull(out["resets_at_ms"]) : null,
        position: n(x["position"]),
        account,
        model,
        tier: sOrNull(x["tier"]),
        eligible: b(x["eligible"]),
        reasons: arr(x["exclusions"]).map((e) => (typeof e === "string" ? e : s(obj(e)["reason"]) || s(obj(e)["kind"]) || "excluded")),
        chosen: !!selected && selected.account === account && selected.model === model,
        nextEligibleAt: nOrNull(x["next_eligible_at_ms"]),
      };
    }),
  };
}

// -- Legacy Export v1 import ----------------------------------------------------------

export interface ReauthItem {
  id: string;
  kind: string;
  name: string;
  status: "pending" | "completed";
}

export interface ImportResult {
  verified: boolean;
  dryRun: boolean;
  importId: string | null;
  exportId: string;
  keyId: string;
  counts: { kind: string; count: number }[];
  planned: { kind: string; id: string; action: string }[];
  reauth: ReauthItem[];
  materialized: number;
}

export function normalizeReauth(raw: unknown): ReauthItem[] {
  return arr(raw)
    .map((r) => {
      const o = obj(r);
      const id = s(o["requirement_id"]);
      return id ? { id, kind: s(o["integration_kind"]), name: s(o["display_name"]) || id, status: s(o["status"]) === "completed" ? ("completed" as const) : ("pending" as const) } : null;
    })
    .filter((r): r is ReauthItem => r !== null);
}

export function normalizeImport(raw: unknown): ImportResult {
  const o = obj(raw);
  const counts = obj(o["counts"]);
  return {
    verified: b(o["verified"]),
    dryRun: b(o["dry_run"]),
    importId: sOrNull(o["import_id"]),
    exportId: s(o["export_id"]),
    keyId: s(o["key_id"]),
    counts: Object.entries(counts).map(([kind, c]) => ({ kind, count: n(c) })),
    planned: arr(o["planned"]).map((p) => {
      const x = obj(p);
      return { kind: s(x["kind"]), id: s(x["id"]), action: s(x["action"]) };
    }),
    reauth: normalizeReauth(o["reauth"]),
    materialized: n(o["materialized_files"]),
  };
}

export function reauthProgress(items: readonly ReauthItem[]): { done: number; total: number; complete: boolean } {
  const done = items.filter((i) => i.status === "completed").length;
  return { done, total: items.length, complete: done === items.length };
}

/** `import.status` → the latest import's re-auth checklist. */
export function normalizeImportStatus(raw: unknown): { importId: string | null; status: string; reauth: ReauthItem[] } {
  const first = obj(arr(obj(raw)["imports"])[0]);
  return { importId: sOrNull(first["import_id"]), status: s(first["status"]), reauth: normalizeReauth(first["reauth"]) };
}
