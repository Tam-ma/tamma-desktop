/**
 * Pure structured view extractor for workflow document bodies (e.g. Plan,
 * TestPlan, Findings, Prose) so human acceptance cards render readable text
 * directly instead of showing "This decision has no rendered page."
 */
import { arr, obj, s, sOrNull } from "../ipc/daemon-ops";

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

function stringList(v: unknown): string[] {
  return arr(v).filter((x): x is string => typeof x === "string" && x.trim().length > 0);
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
  return Object.entries(o).map(([key, value]) => {
    const text = formatEntry(value);
    return text ? `${key}: ${text}` : "";
  }).filter(Boolean).join(", ") || null;
}

export function extractDocumentView(body: Record<string, unknown> | null | undefined): DocumentView | null {
  if (!body || typeof body !== "object") return null;
  const summary =
    sOrNull(body["summary"]) ??
    sOrNull(body["overview"]) ??
    sOrNull(body["recommendation"]) ??
    sOrNull(body["problemStatement"]) ??
    null;
  const bodyText =
    sOrNull(body["markdown"]) ??
    sOrNull(body["content"]) ??
    sOrNull(body["body"]) ??
    null;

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

  const skip = new Set(["summary", "overview", "recommendation", "problemStatement", "markdown", "content", "body", "tasks"]);
  const sections: DocumentSectionView[] = [];
  for (const [key, val] of Object.entries(body)) {
    if (skip.has(key) || val === null || val === undefined) continue;
    const heading = key
      .replace(/([a-z])([A-Z])/g, "$1 $2")
      .replace(/[_-]+/g, " ")
      .replace(/^./, (c) => c.toUpperCase());
    if (typeof val === "string" && val.trim()) {
      sections.push({ heading, items: [val.trim()] });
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
      view.summary, view.bodyText,
      ...view.tasks.map((task, index) => [`${index + 1}. ${task.title}`, task.files.join(", "), task.testIntent].filter(Boolean).join("\n")),
      ...view.sections.map(section => [section.heading, ...section.items.map(item => `• ${section.heading === "Verdict" ? item.replaceAll("_", " ") : item}`)].join("\n")),
    ].filter(Boolean).join("\n\n");
  } catch {
    return streaming ? "" : text;
  }
}
