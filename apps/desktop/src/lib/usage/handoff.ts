/**
 * `ContextHandoff` (D3 artifact) → inspectable summary for the D6-4 drawer.
 * The provider-native thread handle is reduced to "retained / fresh thread":
 * the raw native session id never leaves this function.
 */
import { arr, n, obj, s, sOrNull } from "../ipc/daemon-ops";
import type { FailoverEntry, FailoverReason } from "../ipc/types";
import { redactSecrets } from "../redact";

export interface HandoffSummary {
  id: string;
  workflowId: string;
  target: string;
  strategy: string;
  coveredRuns: number[];
  throughOrdinal: number;
  checkpointId: string | null;
  summary: string;
  generator: string;
  status: string;
  createdAt: number | null;
  /** True when the daemon keeps a native thread to resume (its id is never shown). */
  nativeThreadRetained: boolean;
}

export function normalizeHandoff(raw: unknown): HandoffSummary {
  const o = obj(raw);
  const created = n(o["created_at_ms"], Number.NaN);
  return {
    id: s(o["handoff_id"]),
    workflowId: s(o["workflow_id"]),
    target: s(o["target_instance_id"]),
    strategy: s(o["strategy"], "unknown"),
    coveredRuns: arr(o["covered_runs"]).filter((x): x is number => typeof x === "number"),
    throughOrdinal: n(o["through_ordinal"]),
    checkpointId: sOrNull(o["checkpoint_id"]),
    summary: redactSecrets(s(o["summary"])),
    generator: s(o["generator"]),
    status: s(o["status"], "planned"),
    createdAt: Number.isFinite(created) ? created : null,
    nativeThreadRetained: typeof o["target_native_thread_id"] === "string" && (o["target_native_thread_id"] as string).length > 0,
  };
}

/** Manual and automatic switches are labelled differently everywhere (D6-4 AC4). */
export function switchKind(reason: FailoverReason): "manual" | "automatic" | "recovered" {
  if (reason === "manual") return "manual";
  if (reason === "recovered") return "recovered";
  return "automatic";
}

/** Newest-first failover timeline. */
export function timeline(entries: readonly FailoverEntry[]): FailoverEntry[] {
  return entries.slice().sort((a, b) => b.at - a.at);
}
