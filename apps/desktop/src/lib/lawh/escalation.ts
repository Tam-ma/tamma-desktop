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
  /**
   * Internal parser or formatting diagnostics kept out of the user-facing card prompt and
   * shown only when the collapsed Details section is opened.
   */
  technicalDetails?: string[];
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

export function escalationTitle(title: string): string {
  const match = legacyTitle.exec(title.trim());
  if (!match) return title;
  const stage = match[1]!;
  if (match[2] || /^Plan$/i.test(stage)) return i18n.t("decision.escalation.title", { stage });
  return stage.charAt(0).toUpperCase() + stage.slice(1);
}

export function readEscalation(title: string, subject: unknown, reason?: unknown, previous?: EscalationContext): EscalationContext {
  const fields = obj(subject);
  const evidence = obj(fields["evidence"]);
  const settle = obj(fields["settle"] ?? evidence["settle"]);
  const match = legacyTitle.exec(title.trim());
  const stage = text(fields["stage_id"]) ?? match?.[1] ?? text(fields["id"]);
  const taskReason = text(reason);
  const reasonCode = text(evidence["outcome"]) ?? match?.[2] ?? taskReason ?? previous?.reasonCode ?? null;
  const details = [
    ...arr(fields["issues"]), ...arr(evidence["issues"]), ...arr(evidence["violations"]),
    ...[fields["open_disagreement"], evidence["open_disagreement"]].flatMap((value) => Array.isArray(value) ? value : [value]),
  ];
  const issues: string[] = [];
  const technicalDetails: string[] = [];
  for (const value of details) {
    const issue = obj(value);
    const description = text(value) ?? text(issue["description"]) ?? text(issue["message"]) ?? text(issue["summary"]);
    if (!description) continue;
    if (isRawParserViolation(issue, description)) {
      technicalDetails.push(description);
      continue;
    }
    const action = text(issue["proposedAction"]) ?? text(issue["proposed_action"]);
    issues.push(action && action !== description ? `${description}\n${action}` : description);
  }
  for (const value of arr(evidence["technical_details"])) {
    const detail = obj(value);
    const description = text(value) ?? text(detail["message"]) ?? text(detail["description"]) ?? text(detail["summary"]);
    if (description) technicalDetails.push(description);
  }
  const valid = evidence["valid_reviews"];
  const expected = evidence["reviewers"];
  const reviews = typeof valid === "number" && typeof expected === "number" && valid >= 0 && expected > 0 && valid <= expected
    ? { valid, expected }
    : previous?.reviews ?? null;
  const dedupTechnical = technicalDetails.length ? [...new Set(technicalDetails)] : previous?.technicalDetails;
  return {
    reasonCode,
    reason: text(settle["reason"]) ?? text(evidence["reason"]) ?? text(fields["last_failure"]) ?? text(evidence["summary"]) ??
      (taskReason && /\s/.test(taskReason) ? taskReason : previous?.reason ?? null),
    question: text(evidence["question"]) ?? text(fields["question"]) ?? previous?.question ?? null,
    issues: issues.length ? [...new Set(issues)] : previous?.issues ?? [],
    reviews,
    reviewKind: stage?.toLowerCase() === "plan" ? "plan"
      : fields["review_rounds"] !== undefined || stage?.toLowerCase() === "review" ? "diff" : previous?.reviewKind ?? null,
    reviewId: text(evidence["review_id"]) ?? text(fields["review_id"]) ?? previous?.reviewId ?? null,
    designBudget: readDesignBudget(evidence) ?? previous?.designBudget ?? null,
    designAllow: evidence["designBudget"] !== null && typeof evidence["designBudget"] === "object"
      ? true
      : previous?.designAllow ?? false,
    designCreate: readDesignCreate(evidence) ?? previous?.designCreate ?? null,
    ...(dedupTechnical?.length ? { technicalDetails: dedupTechnical } : {}),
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
  if (context.question && (!summary.trim() || /^Stage .+? asks:/i.test(summary))) return escalationText(context.question);
  if (!summary.trim() || /^Stage .+? stopped with \w+; request a revision or reject\.$/i.test(summary.trim())) {
    return escalationReason(context) || i18n.t("decision.escalation.needsPerson");
  }
  const legacyInvalid = LEGACY_STAGE_INVALID_RE.exec(summary.trim());
  if (legacyInvalid && (context.reason || context.technicalDetails?.length)) {
    if (context.reason) return escalationText(context.reason);
    const what = legacyInvalid[1]!.toLowerCase() === "change" ? "review" : legacyInvalid[1]!;
    return `The model did not return a usable ${what} after retrying. Request a revision to try again, or reject to stop.`;
  }
  return escalationText(summary.replace(/Answer it to run the stage again, or reject\./i, ""));
}
