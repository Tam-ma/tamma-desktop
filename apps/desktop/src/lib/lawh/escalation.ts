import type { MessageKey } from "../i18n/catalog.en";
import { i18n } from "../i18n/i18n.svelte";
import { arr, obj, sOrNull } from "../ipc/daemon-ops";
import type { ReviewKind } from "../ipc/types";

const REASON_KEYS = new Map<string, MessageKey>([
  ["ReviewUndecidable", "decision.escalation.reviewUndecidable"],
  ["BudgetExhausted", "decision.escalation.budgetExhausted"],
  ["RoundsExhausted", "decision.escalation.roundsExhausted"],
  ["ValidationExhausted", "decision.escalation.validationExhausted"],
  ["AmbiguityAboveThreshold", "decision.escalation.ambiguity"],
  ["NeedsPerson", "decision.escalation.needsPerson"],
]);

export interface EscalationContext {
  reasonCode: string | null;
  reason: string | null;
  question: string | null;
  issues: string[];
  /** Raw technical validator diagnostics, kept collapsed under Details. */
  technicalDetails?: string[];
  reviews: { valid: number; expected: number } | null;
  reviewKind: ReviewKind | null;
  reviewId: string | null;
  /**
   * Set when Tamma asks before a Juice design and a budget would stop the asking: no budget is
   * set, or this month's is used up. The card then links to the Juice budget setting.
   */
  designBudget?: DesignBudgetAsk | null;
  /** The ask is before one Juice design: its accept runs exactly that design, once. */
  designAllow?: boolean;
  /**
   * Everything Allow would send for that design, as the designer wrote it (shown apart, never
   * as Tamma's words): the whole prompt, how many designs, image links, model and reference ids.
   */
  designCreate?: DesignCreate | null;
}

export type DesignBudgetAsk = "none" | "used_up";
/** Where the Juice budget setting lives: Settings → Automation → Juice budget. */
export const DESIGN_BUDGET_SETTING = { section: "automation", page: "design-budget" } as const;

/**
 * The page names tammad may write for that setting: its section was called Agents before
 * Settings was reorganised, and an older tammad still names it that way.
 */
const DESIGN_BUDGET_PAGES: readonly string[] = [`${DESIGN_BUDGET_SETTING.section}/${DESIGN_BUDGET_SETTING.page}`, "agents/design-budget"];

/** Only an ask the budget could have answered links to the setting (tammad names the page). */
function readDesignBudget(evidence: Record<string, unknown>): DesignBudgetAsk | null {
  const budget = obj(evidence["designBudget"]);
  const linked = typeof budget["settings"] === "string" && DESIGN_BUDGET_PAGES.includes(budget["settings"]);
  return linked && (budget["state"] === "none" || budget["state"] === "used_up") ? budget["state"] : null;
}

export interface DesignCreate {
  prompt: string;
  count: number;
  images: string[];
  model: string | null;
  referenceIds: string[];
}

const strings = (value: unknown): string[] => arr(value).flatMap((v) => (typeof v === "string" && v ? [v] : []));

function readDesignCreate(evidence: Record<string, unknown>): DesignCreate | null {
  // Only an ask before a Juice design carries `create`, and tammad always writes its prompt
  // (whole, as Allow sends it) and its count.
  const raw = obj(evidence["designBudget"])["create"];
  if (raw === undefined) return null;
  const create = obj(raw);
  return {
    prompt: String(create["prompt"]),
    count: Number(create["count"]),
    images: strings(create["images"]),
    model: text(create["model"]),
    referenceIds: strings(create["reference_ids"]),
  };
}

const legacyTitle = /^Escalated:\s*(.+?)(?:\s+\(([A-Za-z][A-Za-z0-9_]*)\))?$/i;
const text = (value: unknown): string | null => sOrNull(value)?.trim() || null;

const PLAIN_STAGE_SUBJECTS: Record<string, string> = {
  brief: "work brief",
  "work-brief": "work brief",
  epic: "epic",
  stories: "stories",
  work_brief: "work brief",
  workbrief: "work brief",
  plan: "plan",
  review: "change",
  diff_review: "change",
  testspec: "test plan",
  test_spec: "test plan",
  "test-spec": "test plan",
  testplan: "test plan",
  test_plan: "test plan",
  "test-plan": "test plan",
  findings: "research",
  research: "research",
  ambiguity: "clarity check",
  ambiguityassessment: "clarity check",
  "ambiguity-assessment": "clarity check",
  triagedecision: "triage",
  "triage-decision": "triage",
  triage: "triage",
  acceptancecriteria: "acceptance criteria",
  "acceptance-criteria": "acceptance criteria",
  backlogordering: "backlog order",
  "backlog-ordering": "backlog order",
  sprintplan: "sprint plan",
  "sprint-plan": "sprint plan",
  threatmodel: "threat model",
  "threat-model": "threat model",
  uxspec: "design brief",
  ux_design: "design brief",
  "ux-spec": "design brief",
  clarification: "clarification",
  decomposition: "task breakdown",
  design: "design",
  diagnosis: "diagnosis",
  prose: "document",
};

function plainStageSubject(raw: string): string | null {
  return PLAIN_STAGE_SUBJECTS[raw.trim().toLowerCase()] ?? null;
}

function capitalize(value: string): string {
  return value ? value.charAt(0).toUpperCase() + value.slice(1) : value;
}

function clipPlain(value: string, max: number): string {
  const trimmed = value.trim();
  return trimmed.length <= max ? trimmed : `${trimmed.slice(0, max)}…`;
}

function extractAskedQuote(message: string, after?: string): string | null {
  let haystack = message;
  if (after) {
    const idx = message.indexOf(after);
    if (idx < 0) return null;
    haystack = message.slice(idx + after.length);
  }
  const marker = haystack.indexOf('): "');
  if (marker < 0) return null;
  const rest = haystack.slice(marker + 4);
  const endDot = rest.indexOf('". ');
  const end = endDot > 0 ? endDot : rest.lastIndexOf('"');
  return end > 0 ? clipPlain(rest.slice(0, end), 140) : null;
}

/** Translates a raw validator violation into a concise plain-language human sentence. */
function plainViolationIssue(violation: Record<string, unknown>, stageSubject?: string | null): string {
  const code = text(violation["code"]) ?? "";
  const message = text(violation["message"]) ?? text(violation["description"]) ?? text(violation["summary"]) ?? "";
  const subject = stageSubject ?? "document";
  if (code === "ASKED.EXACT_STRING_CHANGED") {
    const exactOpen = ' gives the exact string "';
    const exactClose = '", character for character';
    const openIdx = message.indexOf(exactOpen);
    if (openIdx >= 0) {
      const origin = message.slice(0, openIdx).trim();
      const rest = message.slice(openIdx + exactOpen.length);
      const closeIdx = rest.indexOf(exactClose);
      if (closeIdx >= 0) {
        const exact = clipPlain(rest.slice(0, closeIdx), 100);
        return origin
          ? `The draft does not match the exact wording "${exact}" required by ${origin}.`
          : `The draft does not match the exact wording "${exact}" from the requirements.`;
      }
    }
    return "The draft does not match an exact phrase required by your request.";
  }
  if (code === "ASKED.ITEM_CONTRADICTED") {
    const quote = extractAskedQuote(message, "but the person asked for ");
    return quote
      ? `The draft marks something you asked for as out of scope or unsupported: "${quote}".`
      : "The draft marks something you asked for as out of scope or unsupported.";
  }
  if (code === "ASKED.ITEM_UNCLEAR") {
    const quote = extractAskedQuote(message, "and the person asked for ");
    return quote
      ? `A line in the draft may leave out something you asked for: "${quote}".`
      : "A line in the draft may leave out something you asked for.";
  }
  if (code === "ASKED.ITEM_MISSING") {
    const quote = extractAskedQuote(message);
    return quote
      ? `The draft leaves out something you asked for: "${quote}".`
      : "The draft leaves out something you asked for.";
  }
  if (code === "SHAPE.TOO_BIG") {
    return "A section of the draft exceeded the maximum allowed length and needs to be shortened.";
  }
  if (code === "PLAN.TOO_LARGE" || code === "TEST_SPEC.TOO_LARGE") {
    return `The draft ${subject} exceeded the maximum size limit and needs to be shortened.`;
  }
  if (
    code.startsWith("SHAPE.") ||
    code === "DOCUMENT.NOT_JSON" ||
    code === "DOCUMENT.EXAMPLE_COPIED"
  ) {
    return `The draft did not match the expected structure for a ${subject}.`;
  }
  if (
    code === "PLAN.ACCEPTANCE_TEST_MISSING" ||
    code === "PLAN.ACCEPTANCE_TEST_UNNAMED" ||
    code === "PLAN.UNKNOWN_CRITERION"
  ) {
    return "The plan's acceptance test list does not match every acceptance criterion in the requirements.";
  }
  if (code === "PLAN.REVIEW_ISSUE_UNADDRESSED") {
    return "The updated plan did not address every blocking or major review comment.";
  }
  if (code) {
    return `The draft ${subject} did not pass an automatic check.`;
  }
  return message;
}

function formatTechnicalViolation(violation: unknown): string | null {
  const direct = text(violation);
  if (direct) return direct;
  const v = obj(violation);
  const code = text(v["code"]);
  const pointer = text(v["pointer"]);
  const message = text(v["message"]) ?? text(v["description"]) ?? text(v["summary"]);
  if (!code && !message) return null;
  const loc = pointer ? ` (${pointer})` : "";
  if (code && message) return `${code}${loc}: ${message}`;
  return code ? `${code}${loc}` : message;
}

export function escalationTitle(title: string): string {
  const trimmed = title.trim();
  const match = legacyTitle.exec(trimmed);
  if (match) {
    const rawStage = match[1]!;
    const stage = capitalize(plainStageSubject(rawStage) ?? rawStage);
    if (match[2] || /^Plan$/i.test(rawStage)) return i18n.t("decision.escalation.title", { stage });
    return stage;
  }
  const typed = /^([A-Z][A-Za-z0-9_-]+)(\s+(?:review\s+)?needs your (?:input|decision|answer))$/i.exec(trimmed);
  if (typed) {
    const plain = plainStageSubject(typed[1]!);
    if (plain) return `${capitalize(plain)}${typed[2]!}`;
  }
  return title;
}

export function readEscalation(title: string, subject: unknown, reason?: unknown, previous?: EscalationContext): EscalationContext {
  const fields = obj(subject);
  const evidence = obj(fields["evidence"]);
  const settle = obj(fields["settle"] ?? evidence["settle"]);
  const match = legacyTitle.exec(title.trim());
  const stage = text(fields["stage_id"]) ?? match?.[1] ?? text(fields["id"]);
  const stageSubject =
    (stage && plainStageSubject(stage)) ??
    (stage && plainStageSubject(stage.split(":")[1] ?? "")) ??
    null;
  const taskReason = text(reason);
  const reasonCode = text(evidence["outcome"]) ?? match?.[2] ?? taskReason ?? previous?.reasonCode ?? null;
  const reviewDetails = [
    ...arr(fields["issues"]),
    ...arr(evidence["issues"]),
    ...[fields["open_disagreement"], evidence["open_disagreement"]].flatMap((value) => Array.isArray(value) ? value : [value]),
  ];
  const reviewIssues: string[] = [];
  const rawParserDetails: string[] = [];
  for (const value of reviewDetails) {
    const issue = obj(value);
    const description = text(value) ?? text(issue["description"]) ?? text(issue["message"]) ?? text(issue["summary"]);
    if (!description) continue;
    if (isRawParserViolation(issue, description)) {
      const formatted = formatTechnicalViolation(value) ?? description;
      rawParserDetails.push(formatted);
      continue;
    }
    const action = text(issue["proposedAction"]) ?? text(issue["proposed_action"]);
    reviewIssues.push(action && action !== description ? `${description}\n${action}` : description);
  }
  const violations = arr(evidence["violations"]);
  const plainIssuesFromDaemon = strings(evidence["plain_issues"]);
  const violationIssues = plainIssuesFromDaemon.length
    ? plainIssuesFromDaemon
    : violations.flatMap((value) => {
        const issue = obj(value);
        const description = text(value) ?? text(issue["description"]) ?? text(issue["message"]) ?? text(issue["summary"]);
        if (description && isRawParserViolation(issue, description)) return [];
        const direct = text(value);
        if (direct) return [direct];
        const rendered = plainViolationIssue(issue, stageSubject);
        return rendered ? [rendered] : [];
      });
  const technicalDetails = [
    ...rawParserDetails,
    ...violations.flatMap((value) => {
      const formatted = formatTechnicalViolation(value);
      return formatted ? [formatted] : [];
    }),
    ...arr(evidence["technical_details"]).flatMap((value) => {
      const formatted = formatTechnicalViolation(value);
      return formatted ? [formatted] : [];
    }),
  ];
  const issues = [...reviewIssues, ...violationIssues];
  const valid = evidence["valid_reviews"];
  const expected = evidence["reviewers"];
  const reviews = typeof valid === "number" && typeof expected === "number" && valid >= 0 && expected > 0 && valid <= expected
    ? { valid, expected }
    : previous?.reviews ?? null;
  return {
    reasonCode,
    reason: text(settle["reason"]) ?? text(evidence["reason"]) ?? text(fields["last_failure"]) ?? text(evidence["summary"]) ??
      (taskReason && /\s/.test(taskReason) ? taskReason : previous?.reason ?? null),
    question: text(evidence["question"]) ?? text(fields["question"]) ?? previous?.question ?? null,
    issues: issues.length ? [...new Set(issues)] : previous?.issues ?? [],
    technicalDetails: technicalDetails.length ? [...new Set(technicalDetails)] : previous?.technicalDetails ?? [],
    reviews,
    reviewKind: stage?.toLowerCase() === "plan" ? "plan"
      : fields["review_rounds"] !== undefined || stage?.toLowerCase() === "review" ? "diff" : previous?.reviewKind ?? null,
    reviewId: text(evidence["review_id"]) ?? text(fields["review_id"]) ?? previous?.reviewId ?? null,
    designBudget: readDesignBudget(evidence) ?? previous?.designBudget ?? null,
    designAllow: evidence["designBudget"] !== null && typeof evidence["designBudget"] === "object"
      ? true
      : previous?.designAllow ?? false,
    designCreate: readDesignCreate(evidence) ?? previous?.designCreate ?? null,
  };
}

export function escalationReason(context: EscalationContext): string {
  if (context.reason) return escalationText(context.reason);
  if (context.reviews) return i18n.t("decision.escalation.reviewCount", context.reviews);
  const key = context.reasonCode && REASON_KEYS.get(context.reasonCode);
  return key ? i18n.t(key) : "";
}

export function escalationText(value: string): string {
  return value.replace(/\b(?:ReviewUndecidable|BudgetExhausted|RoundsExhausted|ValidationExhausted|AmbiguityAboveThreshold|NeedsPerson)\b/g,
    (code) => i18n.t(REASON_KEYS.get(code)!));
}

const RAW_PARSER_MESSAGE_RE =
  /^(?:The reply has no JSON object\b|The reply has text (?:before|after) its JSON object\b|The reply ends before its JSON object closes\b|The reply's JSON breaks at line\b|the producer reply did not contain a JSON object\b)/i;

function isRawParserViolation(issue: Record<string, unknown>, description: string): boolean {
  return text(issue["code"]) === "OUTPUT.NOT_JSON" || RAW_PARSER_MESSAGE_RE.test(description);
}

const LEGACY_STAGE_INVALID_RE = /^Stage .+? could not produce a valid (.+?)\. Request a revision or reject\.$/i;

export function escalationSummary(summary: string, context: EscalationContext): string {
  if (context.question && (!summary.trim() || /^(?:Stage .+? asks:|The .+? stage asks:)/i.test(summary))) {
    return escalationText(context.question);
  }
  if (!summary.trim() || /^Stage .+? stopped with \w+; request a revision or reject\.$/i.test(summary.trim())) {
    return escalationReason(context) || i18n.t("decision.escalation.needsPerson");
  }
  const legacyInvalid = LEGACY_STAGE_INVALID_RE.exec(summary.trim());
  if (legacyInvalid && (context.reason || (!context.issues.length && context.technicalDetails?.length))) {
    if (context.reason) return escalationText(context.reason);
    const what = legacyInvalid[1]!.toLowerCase() === "change" ? "review" : legacyInvalid[1]!;
    return `The model did not return a usable ${what} after retrying. Request a revision to try again, or reject to stop.`;
  }
  const normalizedStage = summary.replace(/^Stage\s+([A-Za-z0-9_-]+)\s+/i, (whole, stageId: string) => {
    const plain = plainStageSubject(stageId);
    return plain ? `The ${plain} stage ` : whole;
  });
  return escalationText(normalizedStage.replace(/Answer it to run the stage again, or reject\./i, ""));
}
