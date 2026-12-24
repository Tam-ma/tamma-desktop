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
  projectName?: string | null | undefined;
  stepTitles?: Readonly<Record<string, string>> | null | undefined;
}

export interface DecisionDetailRow {
  label: string;
  value: string;
}

const RAW_ID_RE = /^(?:task|wt|doc|wf|bm|pg|dc|lawh|local)-[a-z0-9-]+$/i;
const HEX_OR_UUID_RE = /^(?:[0-9a-f]{8,}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/i;

const STEP_FIELD_TEMPLATES: readonly (readonly [string, string])[] = [
  ["dependsOn", "what '{title}' depends on"],
  ["depends_on", "what '{title}' depends on"],
  ["testIntent", "checks for '{title}'"],
  ["test_intent", "checks for '{title}'"],
  ["files", "files for '{title}'"],
  ["title", "title of '{title}'"],
  ["description", "description of '{title}'"],
  ["estimateHours", "estimate for '{title}'"],
  ["estimate_hours", "estimate for '{title}'"],
];

function isIdentChar(ch: string | undefined): boolean {
  return !!ch && /^[A-Za-z0-9_\-/\\]$/.test(ch);
}

function isStepIdLike(id: string): boolean {
  return id.length >= 2 && (/[-_:]/.test(id) || /\d/.test(id));
}

function atSentenceStart(prefix: string): boolean {
  const trimmed = prefix.trimEnd();
  return trimmed.length === 0 || /[.!?\n]$/.test(trimmed);
}

function capitalizeFirst(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

function replaceStepRefs(input: string, id: string, title: string): string {
  if (!id || !input.includes(id)) return input;
  let out = "";
  let cursor = 0;
  while (cursor < input.length) {
    const start = input.indexOf(id, cursor);
    if (start < 0) break;
    const end = start + id.length;
    const prevChar = start > 0 ? input[start - 1] : undefined;
    const opener = prevChar === "`" || prevChar === '"' || prevChar === "'" ? prevChar : null;
    const beforeOpener = opener ? (start > 1 ? input[start - 2] : undefined) : prevChar;
    const boundaryBefore = !isIdentChar(beforeOpener) && beforeOpener !== ".";

    if (boundaryBefore) {
      if (input[end] === ".") {
        const afterDot = input.slice(end + 1);
        const match = STEP_FIELD_TEMPLATES.find(
          ([field]) => afterDot.startsWith(field) && !/^[A-Za-z0-9_]/.test(afterDot[field.length] ?? ""),
        );
        if (match) {
          const [field, template] = match;
          const afterField = end + 1 + field.length;
          const hasClose = opener !== null && input[afterField] === opener;
          const replaceStart = hasClose ? start - 1 : start;
          const replaceEnd = hasClose ? afterField + 1 : afterField;
          out += input.slice(cursor, replaceStart);
          const phrase = template.replace("{title}", title);
          out += atSentenceStart(out) ? capitalizeFirst(phrase) : phrase;
          cursor = replaceEnd;
          continue;
        }
      }

      const wrapped = opener !== null && input[end] === opener;
      if (wrapped) {
        const afterClose = end + 1;
        if (!isIdentChar(input[afterClose])) {
          out += input.slice(cursor, start - 1);
          out += `'${title}'`;
          cursor = afterClose;
          continue;
        }
      } else if (isStepIdLike(id)) {
        const nextChar = input[end];
        const looksLikeFileExt = nextChar === "." && /^[A-Za-z0-9]$/.test(input[end + 1] ?? "");
        if (!looksLikeFileExt && !isIdentChar(nextChar)) {
          out += input.slice(cursor, start);
          out += `'${title}'`;
          cursor = end;
          continue;
        }
      }
    }

    out += input.slice(cursor, end);
    cursor = end;
  }
  out += input.slice(cursor);
  return out;
}

/**
 * Replaces internal plan step IDs and schema field names (e.g. `task-tests-pagecount.dependsOn`)
 * with human-readable step titles and plain English phrasing.
 */
export function humanizePlanText(text: string, stepTitles: Readonly<Record<string, string>> = {}): string {
  if (!text) return text;
  const pairs = Object.entries(stepTitles)
    .map(([id, title]) => [id.trim(), title.trim()] as const)
    .filter(([id, title]) => id.length > 0 && title.length > 0)
    .sort((a, b) => b[0].length - a[0].length || a[0].localeCompare(b[0]));

  let out = text;
  for (const [id, title] of pairs) {
    out = replaceStepRefs(out, id, title);
  }

  out = out.replace(/`?\bdepends(?:On|_on)\b`?\s*[:=]?\s*\[\s*([^\]]+)\s*\]/g, (_m, list: string) => {
    const items = list
      .split(",")
      .map((part) => part.trim().replace(/^[`"' ]+|[`"' ]+$/g, ""))
      .filter(Boolean)
      .map((part) => `'${part}'`);
    return items.length > 0 ? `depends on ${items.join(", ")}` : "depends on";
  });
  out = out.replace(/`?\bdepends(?:On|_on)\b`?\s*[:=]\s*('[^']+'|"[^"]+")/g, (_m, val: string) => {
    const inner = val.slice(1, -1);
    return `depends on '${inner}'`;
  });
  out = out.replace(/`?\.depends(?:On|_on)\b`?/g, " dependencies");
  out = out.replace(/`?\bdepends(?:On|_on)\b`?/g, "depends on");
  out = out.replace(/`?\.test(?:Intent|_intent)\b`?/g, " checks");
  out = out.replace(/`?\btest(?:Intent|_intent)\b`?/g, "checks");
  out = out.replace(/`?\.?addressedComments\b`?/g, "review replies");
  return out;
}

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

function formatEntry(v: unknown, stepTitles: Readonly<Record<string, string>> = {}): string | null {
  if (typeof v === "string") return humanizePlanText(v.trim(), stepTitles) || null;
  if (typeof v === "number" || typeof v === "boolean") return String(v);
  if (!v || typeof v !== "object" || Array.isArray(v)) return null;
  const o = v as Record<string, unknown>;
  const rawId = sOrNull(o["id"]) ?? sOrNull(o["questionId"]);
  const id = rawId && !isOpaqueId(rawId) && !(rawId in stepTitles) ? rawId : null;
  const rawTitle =
    sOrNull(o["title"]) ??
    sOrNull(o["name"]) ??
    sOrNull(o["question"]) ??
    sOrNull(o["statement"]) ??
    sOrNull(o["description"]) ??
    sOrNull(o["response"]) ??
    sOrNull(o["summary"]);
  const rawDetail =
    sOrNull(o["proposedAction"]) ??
    sOrNull(o["detail"]) ??
    sOrNull(o["rationale"]) ??
    sOrNull(o["mitigation"]) ??
    sOrNull(o["expected"]);
  const title = rawTitle ? humanizePlanText(rawTitle, stepTitles) : null;
  const detail = rawDetail ? humanizePlanText(rawDetail, stepTitles) : null;
  const head = [id, sOrNull(o["severity"]), title].filter(Boolean).join(": ");
  if (head && detail && detail !== title) return `${head} — ${detail}`;
  if (head) return head;
  if (detail) return detail;
  return (
    Object.entries(o)
      .map(([key, value]) => {
        const text = formatEntry(value, stepTitles);
        return text ? `${key}: ${text}` : "";
      })
      .filter(Boolean)
      .join(", ") || null
  );
}

const DOC_TYPE_LABELS: Record<string, string> = {
  "work-brief": "Work brief",
  epic: "Epic",
  stories: "Stories",
  nfr: "Non-functional requirements",
  components: "Component designs",
  work_brief: "Work brief",
  plan: "Plan",
  "test-spec": "Test plan",
  test_spec: "Test plan",
  "test-plan": "Test plan",
  findings: "Research",
  clarification: "Clarity check",
  diagnosis: "Diagnosis",
  design: "Design",
  "ux-spec": "Design brief",
  ux_spec: "Design brief",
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

  const rawTasks = arr(body["tasks"]).flatMap((row): PlanTaskView[] => {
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

  const stepTitles: Record<string, string> = { ...(opts.stepTitles ?? {}) };
  for (const task of rawTasks) {
    if (task.id && task.title) stepTitles[task.id] = task.title;
  }

  const tasks: PlanTaskView[] = rawTasks.map((task) => ({
    ...task,
    title: humanizePlanText(task.title, stepTitles),
    testIntent: task.testIntent ? humanizePlanText(task.testIntent, stepTitles) : null,
    dependsOn: task.dependsOn.map((depId) => stepTitles[depId] ?? humanizePlanText(depId, stepTitles)),
  }));

  const rawSummary =
    sOrNull(body["summary"]) ??
    sOrNull(body["overview"]) ??
    sOrNull(body["recommendation"]) ??
    sOrNull(body["problemStatement"]) ??
    null;
  const summary = rawSummary ? humanizePlanText(rawSummary, stepTitles) : null;
  const rawBodyText = sOrNull(body["markdown"]) ?? sOrNull(body["content"]) ?? sOrNull(body["body"]) ?? null;
  const bodyText = rawBodyText ? humanizePlanText(rawBodyText, stepTitles) : null;

  const skip = new Set(["summary", "overview", "recommendation", "problemStatement", "markdown", "content", "body", "tasks", "title"]);
  const sections: DocumentSectionView[] = [];
  for (const [key, val] of Object.entries(body)) {
    if (skip.has(key) || val === null || val === undefined) continue;
    const heading =
      key === "addressedComments"
        ? "Review replies"
        : key
            .replace(/([a-z])([A-Z])/g, "$1 $2")
            .replace(/[_-]+/g, " ")
            .replace(/^./, (c) => c.toUpperCase());
    if (key === "subject") {
      const text = formatSubjectValue(val, opts.projectName);
      if (text) sections.push({ heading, items: [text] });
      continue;
    }
    if (typeof val === "string" && val.trim()) {
      const cleaned = heading === "Verdict" ? val.trim().replaceAll("_", " ") : humanizePlanText(val.trim(), stepTitles);
      sections.push({ heading, items: [cleaned] });
    } else if (Array.isArray(val) && val.length > 0) {
      const items = val.map((entry) => formatEntry(entry, stepTitles)).filter((x): x is string => !!x);
      if (items.length > 0) sections.push({ heading, items });
    } else if (typeof val === "object") {
      const text = formatEntry(val, stepTitles);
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
      ...view.tasks.map((task, index) =>
        [
          `${index + 1}. ${task.title}`,
          task.files.join(", "),
          task.testIntent,
          task.dependsOn.length > 0 ? `depends on ${task.dependsOn.map((dep) => `'${dep}'`).join(", ")}` : "",
        ]
          .filter(Boolean)
          .join("\n"),
      ),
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
