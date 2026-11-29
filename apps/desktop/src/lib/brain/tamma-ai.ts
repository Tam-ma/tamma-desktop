/**
 * Wave 14C: normalizers for the Tamma AI (`brain.*`) ops. Daemon payloads are untrusted, so
 * every reader is defensive. Nothing here ever holds a seat credential or Brain directive
 * content — tammad never returns either.
 */
import { arr, b, n, obj, s, sOrNull } from "../ipc/daemon-ops";

export type BrainMode = "free_basic_local" | "paid_tamma_ai";

export interface BrainStatus {
  mode: BrainMode;
  enabled: boolean;
  brainUrl: string;
  deviceId: string;
  thumbprint: string;
  registered: boolean;
  signedIn: boolean;
  seatTier: string;
  activeRuns: number;
}

export interface BrainRun {
  runId: string;
  parentRunId: string | null;
  depth: number;
  workflowId: string;
  status: string;
  stageId: string | null;
  errorCode: string | null;
  children: BrainRun[];
}

/** Guidance shown for structured Brain failures (i18n key suffixes). */
export type BrainGuidance = "entitlement" | "retired" | "cell" | "signin" | "device" | "url" | null;

const SEAT_TIERS = new Set(["free", "pro", "team", "enterprise"]);

export function normalizeBrainStatus(v: unknown): BrainStatus {
  const o = obj(v);
  const enabled = b(o["tamma_ai_enabled"]);
  const tier = s(o["seat_tier"], "free");
  return {
    mode: enabled ? "paid_tamma_ai" : "free_basic_local",
    enabled,
    brainUrl: s(o["brain_url"]),
    deviceId: s(o["device_id"]),
    thumbprint: s(o["key_thumbprint"]),
    registered: b(o["device_registered"]),
    signedIn: b(o["signed_in"]),
    seatTier: SEAT_TIERS.has(tier) ? tier : "free",
    activeRuns: Math.max(0, n(o["active_runs"])),
  };
}

export function normalizeBrainRun(v: unknown, depth = 0): BrainRun {
  const o = obj(v);
  return {
    runId: s(o["run_id"]),
    parentRunId: sOrNull(o["parent_run_id"]),
    depth: n(o["depth"]),
    workflowId: s(o["workflow_id"]),
    status: s(o["status"], "unknown"),
    stageId: sOrNull(o["stage_id"]),
    errorCode: sOrNull(o["last_error_code"]) ?? sOrNull(o["escalation_code"]),
    // Children are one level deep in `brain.run.status`; never recurse unboundedly.
    children: depth > 0 ? [] : arr(o["children"]).map((c) => normalizeBrainRun(c, depth + 1)),
  };
}

export function normalizeRunList(v: unknown): BrainRun[] {
  return arr(obj(v)["runs"]).map((r) => normalizeBrainRun(r, 1));
}

/** Maps a structured error code onto inline guidance. */
export function guidanceFor(code: string | null | undefined): BrainGuidance {
  switch (code) {
    case "ENTITLEMENT.TAMMA_AI_REQUIRED":
      return "entitlement";
    case "WORKFLOW.VERSION_RETIRED":
      return "retired";
    case "CELL.UNAVAILABLE":
    case "CELL.UPSTREAM_ERROR":
      return "cell";
    case "BRAIN.NOT_SIGNED_IN":
    case "BRAIN.UNAUTHORIZED":
      return "signin";
    case "BRAIN.DEVICE_NOT_REGISTERED":
      return "device";
    case "BRAIN.INVALID_URL":
      return "url";
    default:
      return null;
  }
}

/** Shortens a thumbprint for display (`abcd…wxyz`). */
export function shortThumb(t: string): string {
  return t.length > 12 ? `${t.slice(0, 6)}…${t.slice(-4)}` : t;
}
