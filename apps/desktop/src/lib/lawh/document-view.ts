/**
 * Pure structured view extractor for workflow document bodies (e.g. Plan,
 * TestPlan, Findings, Prose, Review) so human acceptance cards render readable
 * text directly without leaking opaque worktree or document identifiers.
 */
import { arr, obj, s, sOrNull } from "../ipc/daemon-ops";
import type { LawhDecision } from "../ipc/types";

export interface PlanTaskView {
  id: string;
  title: string;
  files: string[];
  testIntent: string | null;
  dependsOn: string[];
}

export interface DocumentSectionView {
  heading: string;
  items: string[];
}

export interface DocumentView {
  summary: string | null;
  tasks: PlanTaskView[];
  sections: DocumentSectionView[];
  bodyText: string | null;
}

export interface DocumentViewOptions {
  projectName?: string | null;
}

export interface DecisionDetailRow {
  label: string;
  value: string;
}

const RAW_ID_RE = /^(?:task|wt|doc|wf|bm|pg|dc|lawh)-[a-z0-9-]+$/i;
const HEX_OR_UUID_RE = /^(?:[0-9a-f]{8,}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/i;

export function isOpaqueId(value: string): boolean {
  const trimmed = value.trim();
  return RAW_ID_RE.test(trimmed) || HEX_OR_UUID_RE.test(trimmed);
}

function stringList(v: unknown): string[] {
  return arr(v).filter((x): x is string => typeof x === "string" && x.trim().length > 0);
}

function formatSubjectValue(v: unknown, projectName?: string | null): string | null {
  const cleanProject = projectName?.trim() || "";
  const changeLabel = cleanProject ? `Change in ${cleanProject}` : "Proposed change";
  if (typeof v === "string") {
    const trimmed = v.trim();
    if (!trimmed) return null;
    if (/^wt-/i.test(trimmed) || trimmed.startsWith("diff:")) return changeLabel;
    if (isOpaqueId(trimmed)) return null;
    return trimmed;
  }
  if (!v || typeof v !== "object" || Array.isArray(v)) return null;
  const o = v as Record<string, unknown>;
  const title = sOrNull(o["title"]) ?? sOrNull(o["label"]) ?? sOrNull(o["name"]);
  if (title && !isOpaqueId(title)) return title;
  const kind = (sOrNull(o["kind"]) ?? "").toLowerCase();
  const id = sOrNull(o["id"]) ?? "";
  const rev = sOrNull(o["revision"]);
  if (kind === "diff" || kind === "worktree_diff" || /^wt-/i.test(id)) {
    return changeLabel;
  }
  if (kind === "document") {
    return rev ? `Document (revision ${rev})` : "Document";
  }
  if (id && !isOpaqueId(id)) return id;
  return changeLabel;
}

function formatEntry(v: unknown): string | null {
  if (typeof v === "string") return v.trim() || null;
  if (typeof v === "number" || typeof v === "boolean") return String(v);
  if (!v || typeof v !== "object" || Array.isArray(v)) return null;
  const o = v as Record<string, unknown>;
  const id = sOrNull(o["id"]) ?? sOrNull(o["questionId"]);
  const title =
    sOrNull(o["title"]) ??
    sOrNull(o["name"]) ??
    sOrNull(o["question"]) ??
    sOrNull(o["statement"]) ??
    sOrNull(o["description"]) ??
    sOrNull(o["summary"]);
  const detail =
    sOrNull(o["proposedAction"]) ??
    sOrNull(o["detail"]) ??
    sOrNull(o["rationale"]) ??
    sOrNull(o["mitigation"]) ??
    sOrNull(o["expected"]);
  const head = [id, sOrNull(o["severity"]), title].filter(Boolean).join(": ");
  if (head && detail && detail !== title) return `${head} — ${detail}`;
  if (head) return head;
  if (detail) return detail;
  return (
    Object.entries(o)
      .map(([key, value]) => {
        const text = formatEntry(value);
        return text ? `${key}: ${text}` : "";
      })
      .filter(Boolean)
      .join(", ") || null
  );
}

const DOC_TYPE_LABELS: Record<string, string> = {
  plan: "Plan",
  "test-spec": "Test plan",
  test_spec: "Test plan",
  "test-plan": "Test plan",
  findings: "Research",
  clarification: "Clarity check",
  diagnosis: "Diagnosis",
  design: "Design",
};

/**
 * Formats the header line of a DecisionCard using the project name and a plain
 * subject (plan title or "Change in <project>"), never raw task/worktree IDs.
 */
export function formatDecisionHeader(
  decision: Pick<LawhDecision, "title" | "documentType" | "documentBody">,
  projectName: string,
): string {
  const cleanProject = projectName.trim();
  const body = decision.documentBody;
  if (body && typeof body === "object") {
    const docTitle = sOrNull(body["title"]);
    if (docTitle && !isOpaqueId(docTitle)) {
      if (cleanProject && !docTitle.toLowerCase().includes(cleanProject.toLowerCase())) {
        return `${cleanProject} · ${docTitle}`;
      }
      return docTitle;
    }
    if ("subject" in body && body["subject"] !== null && body["subject"] !== undefined) {
      const subj = formatSubjectValue(body["subject"], cleanProject);
      if (subj) {
        if (cleanProject && !subj.toLowerCase().includes(cleanProject.toLowerCase())) {
          return `${cleanProject} · ${subj}`;
        }
        return subj;
      }
    }
  }
  const docType = decision.documentType?.toLowerCase() ?? "";
  if (docType === "review") {
    return cleanProject ? `Change in ${cleanProject}` : "Proposed change";
  }
  if (docType && DOC_TYPE_LABELS[docType]) {
    return cleanProject ? `${cleanProject} · ${DOC_TYPE_LABELS[docType]}` : DOC_TYPE_LABELS[docType]!;
  }
  return cleanProject;
}

/** Technical identifiers for a DecisionCard's collapsed Details disclosure. */
export function decisionDetailRows(decision: LawhDecision): DecisionDetailRow[] {
  const rows: DecisionDetailRow[] = [];
  if (decision.id) rows.push({ label: "ID", value: decision.id });
  if (decision.workflowId) rows.push({ label: "Workflow", value: decision.workflowId });
  if (decision.documentId) rows.push({ label: "Document", value: decision.documentId });
  const rawSubject = decision.documentBody?.["subject"];
  if (rawSubject && typeof rawSubject === "object" && !Array.isArray(rawSubject)) {
    const subObj = rawSubject as Record<string, unknown>;
    const id = sOrNull(subObj["id"]);
    const rev = sOrNull(subObj["revision"]);
    if (id) {
      rows.push({ label: "Subject", value: rev ? `${id}@${rev.slice(0, 12)}` : id });
    }
  } else if (typeof rawSubject === "string" && isOpaqueId(rawSubject)) {
    rows.push({ label: "Subject", value: rawSubject });
  }
  return rows;
}

export function extractDocumentView(
  body: Record<string, unknown> | null | undefined,
  opts: DocumentViewOptions = {},
): DocumentView | null {
  if (!body || typeof body !== "object") return null;
  const summary =
    sOrNull(body["summary"]) ??
    sOrNull(body["overview"]) ??
    sOrNull(body["recommendation"]) ??
    sOrNull(body["problemStatement"]) ??
    null;
  const bodyText = sOrNull(body["markdown"]) ?? sOrNull(body["content"]) ?? sOrNull(body["body"]) ?? null;

  const tasks: PlanTaskView[] = arr(body["tasks"]).flatMap((row): PlanTaskView[] => {
    const t = obj(row);
    const title = sOrNull(t["title"]) ?? sOrNull(t["description"]);
    const id = sOrNull(t["id"]) ?? "";
    if (!title && !id) return [];
    return [
      {
        id,
        title: title ?? id,
        files: stringList(t["files"]),
        testIntent: sOrNull(t["testIntent"]) ?? sOrNull(t["test_intent"]),
        dependsOn: stringList(t["dependsOn"] ?? t["depends_on"]),
      },
    ];
  });

  const skip = new Set(["summary", "overview", "recommendation", "problemStatement", "markdown", "content", "body", "tasks", "title"]);
  const sections: DocumentSectionView[] = [];
  for (const [key, val] of Object.entries(body)) {
    if (skip.has(key) || val === null || val === undefined) continue;
    const heading = key
      .replace(/([a-z])([A-Z])/g, "$1 $2")
      .replace(/[_-]+/g, " ")
      .replace(/^./, (c) => c.toUpperCase());
    if (key === "subject") {
      const text = formatSubjectValue(val, opts.projectName);
      if (text) sections.push({ heading, items: [text] });
      continue;
    }
    if (typeof val === "string" && val.trim()) {
      const cleaned = heading === "Verdict" ? val.trim().replaceAll("_", " ") : val.trim();
      sections.push({ heading, items: [cleaned] });
    } else if (Array.isArray(val) && val.length > 0) {
      const items = val.map(formatEntry).filter((x): x is string => !!x);
      if (items.length > 0) sections.push({ heading, items });
    } else if (typeof val === "object") {
      const text = formatEntry(val);
      if (text) sections.push({ heading, items: [text] });
    } else if (typeof val === "number" || typeof val === "boolean") {
      sections.push({ heading, items: [s(String(val))] });
    }
  }

  if (!summary && !bodyText && tasks.length === 0 && sections.length === 0) return null;
  return { summary, tasks, sections, bodyText };
}

/** Format structured provider output while preserving ordinary conversation text. */
export function readableOutput(text: string, streaming = false): string {
  const input = text.trim();
  if (!input.startsWith("{")) return text;
  try {
    const envelope = obj(JSON.parse(input));
    const view = extractDocumentView(obj(envelope["body"] ?? envelope));
    if (!view) return text;
    return [
      view.summary,
      view.bodyText,
      ...view.tasks.map((task, index) => [`${index + 1}. ${task.title}`, task.files.join(", "), task.testIntent].filter(Boolean).join("\n")),
      ...view.sections.map((section) =>
        [section.heading, ...section.items.map((item) => `• ${section.heading === "Verdict" ? item.replaceAll("_", " ") : item}`)].join("\n"),
      ),
    ]
      .filter(Boolean)
      .join("\n\n");
  } catch {
    return streaming ? "" : text;
  }
}
