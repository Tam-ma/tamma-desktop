/**
 * Document Lineage read model (Story D6-3 AC9–AC11). Renders tammad's
 * `document.lineage` projection — the client never reconstructs lineage from
 * raw DCB events. Generations are computed from `inputIds` (left → right),
 * revisions of one lineage chain parent → child, and the export is a pure
 * client render of the same data.
 */
import { DOCUMENT_TYPES } from "@tamma/document-contracts";
import { arr, obj, s } from "../ipc/daemon-ops";
import { normalizeDocument, normalizeDocuments, type WorkDocument } from "../connectors/model";

export const DOCUMENT_TYPE_KEYS: readonly string[] = DOCUMENT_TYPES.map((d) => d.wire);

export function typeName(wire: string): string {
  return DOCUMENT_TYPES.find((d) => d.wire === wire)?.name ?? wire;
}

export interface Transition {
  from: string | null;
  to: string;
  reason: string;
  at: number | null;
}

export interface DocumentLineage {
  document: WorkDocument;
  issueId: string;
  workflowId: string;
  revisions: WorkDocument[];
  parents: WorkDocument[];
  children: WorkDocument[];
  reviews: WorkDocument[];
  transitions: Transition[];
}

export function normalizeLineage(raw: unknown): DocumentLineage | null {
  const o = obj(raw);
  const document = normalizeDocument(o["document"]);
  if (!document) return null;
  const docs = (k: string) => normalizeDocuments({ documents: o[k] });
  return {
    document,
    issueId: s(o["issue_id"]),
    workflowId: s(o["workflow_id"]),
    revisions: docs("revisions").sort((a, b) => a.revision - b.revision),
    parents: docs("parents"),
    children: docs("children"),
    reviews: docs("reviews"),
    transitions: arr(o["transitions"]).map((t) => {
      const x = obj(t);
      const at = Date.parse(s(x["at"]));
      return { from: typeof x["from"] === "string" ? x["from"] : null, to: s(x["to"]), reason: s(x["reason"]), at: Number.isFinite(at) ? at : null };
    }),
  };
}

/**
 * Latest revision per lineage chain, grouped into generations by input depth
 * (Issue → Findings → Decomposition → Plan → Reviews …), stable by id.
 */
export function generations(docs: readonly WorkDocument[]): WorkDocument[][] {
  const latest = new Map<string, WorkDocument>();
  for (const d of docs) {
    const cur = latest.get(d.lineageId);
    if (!cur || d.revision > cur.revision) latest.set(d.lineageId, d);
  }
  const heads = [...latest.values()];
  const byId = new Map(docs.map((d) => [d.id, d]));
  const lineageOf = (id: string) => byId.get(id)?.lineageId ?? id;
  const depth = new Map<string, number>();
  const visit = (d: WorkDocument, seen: Set<string>): number => {
    const known = depth.get(d.lineageId);
    if (known !== undefined) return known;
    if (seen.has(d.lineageId)) return 0;
    seen.add(d.lineageId);
    let deep = 0;
    for (const input of d.inputIds) {
      const parent = latest.get(lineageOf(input));
      if (parent) deep = Math.max(deep, visit(parent, seen) + 1);
    }
    depth.set(d.lineageId, deep);
    return deep;
  };
  for (const d of heads) visit(d, new Set());
  const cols: WorkDocument[][] = [];
  for (const d of heads) (cols[depth.get(d.lineageId) ?? 0] ??= []).push(d);
  return cols.filter(Boolean).map((c) => c.sort((a, b) => a.id.localeCompare(b.id)));
}

/** Counts per typed kind (all 17 always present, zero when absent). */
export function typeCoverage(docs: readonly WorkDocument[]): { type: string; count: number }[] {
  return DOCUMENT_TYPE_KEYS.map((type) => ({ type, count: docs.filter((d) => d.type === type).length }));
}

export type RingPhase = "produced" | "validating" | "validated" | "in-review" | "revising" | "accepted" | "escalated";

/** Lifecycle ring phase from the projection state (D6-3 AC10). */
export function ringPhase(state: string): RingPhase {
  switch (state) {
    case "draft":
      return "produced";
    case "validated":
      return "validated";
    case "reviewed":
      return "in-review";
    case "rejected":
      return "revising";
    case "accepted":
      return "accepted";
    case "escalated":
      return "escalated";
    default:
      return "validating";
  }
}

/** Markdown export of an issue's chain (⌘E) — a pure render of projection data. */
export function exportMarkdown(issueId: string, docs: readonly WorkDocument[]): string {
  const lines = [`# Document lineage — ${issueId}`, ""];
  generations(docs).forEach((col, i) => {
    lines.push(`## Generation ${i + 1}`, "");
    for (const d of col) {
      lines.push(`- **${typeName(d.type)}** \`${d.id}\` · rev ${d.revision} · schema v${d.schemaVersion} · ${ringPhase(d.state)} · ${d.digest.slice(0, 19)}`);
      if (d.inputIds.length) lines.push(`  - inputs: ${d.inputIds.map((x) => `\`${x}\``).join(", ")}`);
    }
    lines.push("");
  });
  return lines.join("\n");
}
