/**
 * Settings → Automation → Environments: the approval decisions Tamma remembers per project.
 *
 * When the person (or the Orchestrator) answers an approval with "Always allow" or "Always
 * refuse", tammad keeps the request's normalised command shape for that project and answers
 * the same shape later without asking. A remembered decision only lowers an ask within the
 * automation dial; the environment access rules always win. Removing one makes Tamma ask again.
 */
import { arr, obj, s, sOrNull } from "../ipc/daemon-ops";

export interface RememberedDecision {
  entryId: string;
  projectId: string;
  /** Value-free display shape, e.g. `npm test [option, positional] | tail [option]`. */
  shape: string;
  decision: "allow" | "deny";
  source: "person" | "orchestrator";
  decidedBy: string;
  decidedAt: string;
  sourceRequestId: string | null;
  actionId: string;
}

/** Reads `governance.memory.list` defensively: rows without an id, project or shape are dropped. */
export function parseApprovalMemory(raw: unknown): RememberedDecision[] {
  return arr(obj(raw)["entries"]).flatMap((x): RememberedDecision[] => {
    const r = obj(x);
    const entryId = s(r["entry_id"]);
    const projectId = s(r["project_id"]);
    const shape = s(r["shape"]);
    if (!entryId || !projectId || !shape) return [];
    return [{
      entryId,
      projectId,
      shape,
      // Anything unexpected reads as the stricter decision.
      decision: r["decision"] === "allow" ? "allow" : "deny",
      source: r["source"] === "orchestrator" ? "orchestrator" : "person",
      decidedBy: s(r["decided_by"]),
      decidedAt: s(r["decided_at"]),
      sourceRequestId: sOrNull(r["source_request_id"]),
      actionId: s(r["action_id"]),
    }];
  });
}
