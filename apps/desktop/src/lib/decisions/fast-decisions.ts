/**
 * Fast structured decisions (Epic D12 / Story D12-8): settings model, catalog
 * policy serialization (`decisions.consent`, `decisions.P1`..`decisions.P7`),
 * and plain-English decision explanations. P1 and P2 are asked only with full
 * context: in privacy (abstract) mode they stay local and send nothing.
 *
 * All user-facing wording stays plain English and complies with the desktop
 * copy guard (no internal subsystem names).
 */
import { en } from "../i18n/catalog.en";
import { i18n } from "../i18n/i18n.svelte";
import type { DecisionPointPolicyWire, DecisionRoleModelPairWire } from "../ipc/daemon-ops";

export const DECISION_POINT_IDS = ["P1", "P2", "P3", "P4", "P5", "P6", "P7"] as const;
export type DecisionPointId = (typeof DECISION_POINT_IDS)[number];

/** Internal wire point ID emitted for shared decision-module evaluations. */
export const DECISION_MODULE_POINT_ID = "decision_module";

export const DECISION_MODES = ["off", "observe", "recommend", "act"] as const;
export type DecisionMode = (typeof DECISION_MODES)[number];

/** The consent text (English). A consent counts only under the current text version. */
export const FAST_DECISIONS_CONSENT_TEXT = en["fastDecisions.consent.text"];

/**
 * Version of the consent text, stamped by the daemon as `decisions.consent_version` when
 * consent is given. A consent given under an older text does not count.
 */
export const FAST_DECISIONS_CONSENT_VERSION = 2;

/** What Jev requests may carry: real text (`full`, the default) or abstract wording only. */
export type DecisionContextMode = "full" | "abstract";

export const TYPESAFE_KEYS_URL = "https://console.typesafe.ai/settings/keys";

export type KeyStorePlatform = "macos" | "windows" | "linux";

export type DecisionKeyVerifyStatus = "valid" | "rejected" | "rate_limited" | "unreachable" | "missing";

export interface DecisionKeyStatus {
  present: boolean;
  last4: string | null;
}

export interface DecisionKeyVerifyResult {
  valid: boolean;
  status: DecisionKeyVerifyStatus;
}

/** Resolves the OS secret store label platform from host `shell_info.platform` or browser userAgent. */
export function normalizeKeyStorePlatform(
  platform: string | null | undefined,
  userAgent = typeof navigator === "undefined" ? "" : navigator.userAgent,
): KeyStorePlatform {
  const raw = (platform ?? "").trim().toLowerCase();
  if (raw === "macos" || raw === "darwin" || raw === "mac") return "macos";
  if (raw === "windows" || raw === "win32" || raw === "win64") return "windows";
  if (raw === "linux") return "linux";
  if (/macintosh|mac os x|darwin/i.test(userAgent)) return "macos";
  if (/windows|win32|win64/i.test(userAgent)) return "windows";
  return "linux";
}

export const DEFAULT_DEADLINE_MS = 1500;
export const DEFAULT_RETRY_BUDGET = 1;

export interface RoleModelPair {
  small: string;
  large: string;
}

export interface DecisionPointPolicy {
  mode: DecisionMode;
  thresholds: Record<string, number>;
  deadline_ms: number;
  retry_budget: number;
  /** P3-only explicit small/large model pairs per role. */
  role_models: Record<string, RoleModelPair>;
}

export interface FastDecisionSettings {
  /** Consent given under the current consent text. */
  consent: boolean;
  /** Consent was given under an older consent text: it must be given again. */
  consentOutdated: boolean;
  /** `abstract` is the opt-in privacy mode. */
  contextMode: DecisionContextMode;
  /** Experimental opt-in letting fast decisions act (tighten-only) in the shared decision module. */
  actEnabled: boolean;
  points: Record<DecisionPointId, DecisionPointPolicy>;
  generation: number | null;
}

export interface DecisionPointMeta {
  id: DecisionPointId;
  label: string;
  description: string;
  /** P4 can only tighten safety checks, never skip them. */
  tightenOnly?: boolean;
  /** Asked only with full context; in privacy (abstract) mode it sends nothing. */
  fullOnly?: boolean;
}

export const DECISION_POINT_META: readonly DecisionPointMeta[] = [
  {
    id: "P1",
    label: "Chat intent",
    description: "Reads your chat message to tell a question from a request for work or a settings change. Starting work still needs your approval.",
    fullOnly: true,
  },
  {
    id: "P2",
    label: "Clarity check",
    description: "Reads an issue to judge whether it is clear enough to plan, needs one question to its author, or needs your decision.",
    fullOnly: true,
  },
  {
    id: "P3",
    label: "Model size per task",
    description: "Uses role and coarse size buckets so simpler tasks can use your smaller model and harder ones use your larger model.",
  },
  {
    id: "P4",
    label: "Tool safety hints",
    description: "Flags risky action categories for extra review. It can only ask for approval, never skip a safety check.",
    tightenOnly: true,
  },
  {
    id: "P5",
    label: "Review feedback",
    description: "Uses abstract severity tags, counts, and file categories to separate blocking review rounds from minor polish.",
  },
  {
    id: "P6",
    label: "Failure recovery",
    description: "Uses failure class, stage, attempt count, and duration bucket to tell temporary errors apart from failures that need help.",
  },
  {
    id: "P7",
    label: "Notifications",
    description: "Judges from the event class whether an update needs your attention right away or can stay quiet.",
  },
];

export const DECISION_MODE_LABELS: Readonly<Record<DecisionMode, string>> = {
  off: "Off",
  observe: "Compare only",
  recommend: "Show suggestions",
  act: "Use when confident",
};

export const ACTIVE_DECISION_MODES: readonly Exclude<DecisionMode, "off">[] = [
  "observe",
  "recommend",
  "act",
];

export function defaultPointPolicy(): DecisionPointPolicy {
  return {
    mode: "off",
    thresholds: {},
    deadline_ms: DEFAULT_DEADLINE_MS,
    retry_budget: DEFAULT_RETRY_BUDGET,
    role_models: {},
  };
}

export function defaultFastDecisionSettings(): FastDecisionSettings {
  return {
    consent: false,
    consentOutdated: false,
    contextMode: "full",
    actEnabled: false,
    points: {
      P1: defaultPointPolicy(),
      P2: defaultPointPolicy(),
      P3: defaultPointPolicy(),
      P4: defaultPointPolicy(),
      P5: defaultPointPolicy(),
      P6: defaultPointPolicy(),
      P7: defaultPointPolicy(),
    },
    generation: null,
  };
}

function asObj(v: unknown): Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : {};
}

function parseMode(v: unknown): DecisionMode {
  return typeof v === "string" && (DECISION_MODES as readonly string[]).includes(v)
    ? (v as DecisionMode)
    : "off";
}

function parseThresholds(v: unknown): Record<string, number> {
  const src = asObj(v);
  const out: Record<string, number> = {};
  for (const [k, raw] of Object.entries(src)) {
    if (k.length > 0 && typeof raw === "number" && Number.isFinite(raw) && raw >= 0 && raw <= 1) {
      out[k] = raw;
    }
  }
  return out;
}

function parseRoleModels(v: unknown): Record<string, RoleModelPair> {
  const src = asObj(v);
  const out: Record<string, RoleModelPair> = {};
  for (const [role, raw] of Object.entries(src)) {
    const pair = asObj(raw);
    const small = typeof pair["small"] === "string" ? pair["small"].trim() : "";
    const large = typeof pair["large"] === "string" ? pair["large"].trim() : "";
    if (role.trim().length > 0 && small.length > 0 && large.length > 0) {
      out[role.trim()] = { small, large };
    }
  }
  return out;
}

/** Extracts `decisions` from a `config.resolve` response (safe defaults on legacy/missing data). */
export function extractFastDecisionSettings(raw: unknown): FastDecisionSettings {
  const root = asObj(raw);
  const value = asObj(root["value"]);
  const section = Object.keys(value).length > 0 ? asObj(value["decisions"]) : asObj(root["decisions"]);
  const defaults = defaultFastDecisionSettings();
  const version = section["consent_version"];
  const current = typeof version === "number" && version >= FAST_DECISIONS_CONSENT_VERSION;
  const consent = section["consent"] === true && current;
  const consentOutdated = section["consent"] === true && !current;
  const contextMode: DecisionContextMode = section["context_mode"] === "abstract" ? "abstract" : "full";
  const actEnabled = section["act_enabled"] === true;
  const generation = typeof root["generation"] === "number" && Number.isFinite(root["generation"])
    ? root["generation"]
    : null;

  for (const id of DECISION_POINT_IDS) {
    const p = asObj(section[id]);
    const deadlineRaw = p["deadline_ms"];
    const retryRaw = p["retry_budget"];
    defaults.points[id] = {
      mode: parseMode(p["mode"]),
      thresholds: parseThresholds(p["thresholds"]),
      deadline_ms:
        typeof deadlineRaw === "number" && Number.isFinite(deadlineRaw) && deadlineRaw > 0
          ? Math.round(deadlineRaw)
          : DEFAULT_DEADLINE_MS,
      retry_budget:
        typeof retryRaw === "number" && Number.isFinite(retryRaw) && retryRaw >= 0 && retryRaw <= 255
          ? Math.round(retryRaw)
          : DEFAULT_RETRY_BUDGET,
      role_models: id === "P3" ? parseRoleModels(p["role_models"]) : {},
    };
  }

  return { consent, consentOutdated, contextMode, actEnabled, points: defaults.points, generation };
}

/** True only when at least one valid [0, 1] calibrated threshold is configured for the point. */
export function hasCalibratedThresholds(policy: DecisionPointPolicy): boolean {
  const entries = Object.entries(policy.thresholds);
  return (
    entries.some(([key]) => key !== "noul_certainty") &&
    entries.every(([k, v]) => k.length > 0 && typeof v === "number" && Number.isFinite(v) && v >= 0 && v <= 1)
  );
}

/** Serializes one point policy into the exact catalog object shape accepted by `config.set_local`. */
export function toPointPolicyWire(
  pointId: DecisionPointId,
  policy: DecisionPointPolicy,
): DecisionPointPolicyWire {
  const thresholds: Record<string, number> = {};
  for (const [k, v] of Object.entries(policy.thresholds)) {
    if (k.length > 0 && Number.isFinite(v) && v >= 0 && v <= 1) thresholds[k] = v;
  }
  const wire: DecisionPointPolicyWire = {
    mode: policy.mode,
    thresholds,
    deadline_ms: Math.max(1, Math.round(policy.deadline_ms || DEFAULT_DEADLINE_MS)),
    retry_budget: Math.max(0, Math.min(255, Math.round(policy.retry_budget ?? DEFAULT_RETRY_BUDGET))),
  };
  if (pointId === "P3") {
    const pairs: Record<string, DecisionRoleModelPairWire> = {};
    for (const [role, pair] of Object.entries(policy.role_models)) {
      const r = role.trim();
      const small = pair.small.trim();
      const large = pair.large.trim();
      if (r && small && large) {
        pairs[r] = { small, large };
      }
    }
    if (Object.keys(pairs).length > 0) {
      wire.role_models = pairs;
    }
  }
  return wire;
}

// ---------------------------------------------------------------------------
// Decision evaluations & plain-English explanations
// ---------------------------------------------------------------------------

export type DecisionAnswer =
  | { type: "noul"; noul: number }
  | { type: "choice"; choice: string; confidence: number; probabilities: Record<string, number> }
  | { type: "score"; score: number; confidence: number; probabilities: Record<string, number> };

export interface DecisionOutcome {
  /** The model the tool reported running (turn completion for P3). Never filled from the
   *  selected or requested model; absent means unknown. */
  actualModel?: string | null;
  /** The model routing selected for P3. Never shown as the model that ran. */
  selectedModel?: string | null;
  /** Optional plain-English summary supplied by the caller (e.g. P3 `why_this_model`). */
  whyThisModel?: string | null;
  /** Actual action taken (e.g. `"ask"`, `"refuse"`, `"run"`, `"small"`, `"large"`). */
  actualAction?: string | null;
  /** True when the user or a higher-priority policy overrode the fast decision. */
  overridden?: boolean;
  /** True when deterministic safety rules blocked a P4 suggestion to run without asking. */
  blockedByPolicy?: boolean;
}

export interface DecisionEvaluationRecord {
  id: string;
  at: number;
  correlationId: string | null;
  pointId: DecisionPointId | string;
  mode: DecisionMode;
  answers: Record<string, DecisionAnswer>;
  chosenAction: string;
  engine: string;
  fallbackReason: string | null;
  model: string | null;
  latencyMs: number;
  inputTokens: number;
  costUsd: number;
  outcome?: DecisionOutcome;
}

export type ExplanationTone = "applied" | "suggestion" | "shadow" | "blocked" | "fallback";

export interface DecisionExplanation {
  pointLabel: string;
  badge: string;
  tone: ExplanationTone;
  sentence: string;
  confidencePct: number | null;
}

const KNOWN_MODEL_LABELS: Readonly<Record<string, string>> = {
  "claude-haiku": "Claude Haiku",
  "claude-sonnet": "Claude Sonnet",
  "claude-opus": "Claude Opus",
  "gpt-4o-mini": "GPT-4o mini",
  "gpt-4o": "GPT-4o",
  "gpt-5-mini": "GPT-5 mini",
  "gpt-5": "GPT-5",
  "gemini-flash": "Gemini Flash",
  "gemini-pro": "Gemini Pro",
};

/** Turns a model slug such as `claude-haiku-4-5` or `anthropic/claude-haiku` into a readable name. */
export function formatModelName(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  // Already nicely formatted (contains a space and an uppercase letter).
  if (/[A-Z]/.test(trimmed) && /\s/.test(trimmed)) return trimmed;
  const slug = trimmed.includes("/") ? trimmed.slice(trimmed.lastIndexOf("/") + 1) : trimmed;
  const lower = slug.toLowerCase();
  for (const [prefix, label] of Object.entries(KNOWN_MODEL_LABELS)) {
    if (lower === prefix || lower.startsWith(`${prefix}-`) || lower.startsWith(`${prefix}_`)) {
      return label;
    }
  }
  return slug;
}

function pointLabelOf(pointId: string): string {
  if (pointId === DECISION_MODULE_POINT_ID) {
    return en["fastDecisions.sharedDecisionsLabel"];
  }
  return DECISION_POINT_META.find((p) => p.id === pointId)?.label ?? pointId;
}

function primaryEvidence(record: DecisionEvaluationRecord): {
  label: string | null;
  confidencePct: number | null;
  rawChoice: string | null;
  rawScore: number | null;
  rawNoul: number | null;
} {
  const entries = Object.entries(record.answers);
  if (entries.length === 0) {
    return { label: null, confidencePct: null, rawChoice: null, rawScore: null, rawNoul: null };
  }
  // Prefer canonical question names per point when multiple answers are batched.
  const preferredOrder = [
    ...(record.chosenAction === "escalate" ? ["escalate", "choice"] : ["choice", "escalate"]),
    "complexity",
    "disposition",
    "intent",
    "flow",
    "ambiguity",
    "severity",
    "addresses_comment",
    "failure_kind",
    "notify_now",
  ];
  entries.sort(([a], [b]) => {
    const ia = preferredOrder.indexOf(a);
    const ib = preferredOrder.indexOf(b);
    return (ia < 0 ? 99 : ia) - (ib < 0 ? 99 : ib);
  });
  const first = entries[0]!;
  const ans = first[1];
  if (ans.type === "choice") {
    const prob = ans.probabilities[ans.choice];
    const pct = Math.round(Math.max(0, Math.min(1, Number.isFinite(prob) ? prob! : ans.confidence)) * 100);
    return { label: ans.choice, confidencePct: pct, rawChoice: ans.choice, rawScore: null, rawNoul: null };
  }
  if (ans.type === "score") {
    const pct = Math.round(Math.max(0, Math.min(1, ans.confidence)) * 100);
    return { label: String(ans.score), confidencePct: pct, rawChoice: null, rawScore: ans.score, rawNoul: null };
  }
  const pct = Math.round(Math.max(0, Math.min(1, ans.noul >= 0.5 ? ans.noul : 1 - ans.noul)) * 100);
  return { label: ans.noul >= 0.5 ? "yes" : "no", confidencePct: pct, rawChoice: null, rawScore: null, rawNoul: ans.noul };
}

function judgmentPhrase(record: DecisionEvaluationRecord, evidence: ReturnType<typeof primaryEvidence>): string {
  const action = record.chosenAction !== "baseline" ? record.chosenAction : evidence.rawChoice;
  switch (record.pointId) {
    case "P1":
      if (action === "propose_work") return "a request to start work";
      if (action === "settings") return "a settings change";
      if (action === "answer") return "a direct question";
      return "a chat request";
    case "P2":
      if (action === "plan" || (evidence.rawScore !== null && evidence.rawScore <= 1.5)) return "clear enough to plan";
      if (action === "clarify") return "missing key details";
      if (action === "escalate") return "in need of closer review";
      return "a clarity check";
    case "P3":
      if (action === "small" || (evidence.rawScore !== null && evidence.rawScore <= 1.5)) return "a small change";
      if (action === "large" || (evidence.rawScore !== null && evidence.rawScore > 1.5)) return "a larger change";
      return "a task size check";
    case "P4":
      if (action === "refuse") return "a high-risk tool call";
      if (action === "ask") return "a tool call that warrants asking first";
      if (action === "run") return "a routine tool call";
      return "a tool safety check";
    case "P5":
      if (action === "accept_nits" || action === "nit") return "minor review notes only";
      if (action === "review_again" || action === "blocking") return "blocking review feedback";
      return "review feedback";
    case "P6":
      if (action === "retry_once" || action === "transient-retry") return "a temporary error";
      if (action === "ask" || action === "needs-user") return "an error that needs your input";
      if (action === "stop") return "a permanent failure";
      return "a failure check";
    case "P7":
      if (action === "notify" || (evidence.rawNoul !== null && evidence.rawNoul >= 0.5)) return "worth a notification now";
      return "something that can wait quietly";
    case DECISION_MODULE_POINT_ID:
      if (action === "escalate") return "a borderline action that warrants asking first";
      if (action === "deny" || action === "reject") return "an action to block";
      if (action === "request_revision") return "a submission that needs revision";
      if (action === "stop_escalate") return "a failure that needs your input";
      if (action === "allow_once" || action === "accept" || action === "proceed") {
        return "a routine action within your automation level";
      }
      return "a borderline decision";
    default:
      return "a quick decision";
  }
}

/** The selected model, but only when the model that ran is unknown. */
function selectedOnly(record: DecisionEvaluationRecord): string | null {
  return formatModelName(record.outcome?.actualModel) ? null : formatModelName(record.outcome?.selectedModel);
}

function appliedOutcomeClause(record: DecisionEvaluationRecord): string {
  const modelName = formatModelName(record.outcome?.actualModel);
  switch (record.pointId) {
    case "P1":
      if (record.chosenAction === "propose_work") return "so it proposed the work for your approval";
      return "so it replied without starting work";
    case "P2":
      if (record.chosenAction === "plan") return "so it moved straight to planning";
      if (record.chosenAction === "clarify") return "so it asked a clarifying question first";
      return "so it asked for your guidance";
    case "P3":
      if (modelName) return `so it used ${modelName}`;
      return record.chosenAction === "small"
        ? "so it picked your smaller model"
        : "so it picked your larger model";
    case "P4":
      return record.chosenAction === "refuse" || record.outcome?.actualAction === "refuse"
        ? "so it refused the tool call"
        : "so it asked for your approval";
    case "P5":
      return record.chosenAction === "accept_nits"
        ? "so it skipped an extra review round"
        : "so it scheduled another review";
    case "P6":
      if (record.chosenAction === "retry_once") return "so it retried once";
      if (record.chosenAction === "ask") return "so it asked how you want to continue";
      return "so it paused the work";
    case "P7":
      return record.chosenAction === "notify"
        ? "so it sent a notification"
        : "so it kept quiet";
    case DECISION_MODULE_POINT_ID:
      if (record.chosenAction === "escalate") return "so it asked for your approval";
      if (record.chosenAction === "deny" || record.chosenAction === "reject") return "so it blocked the action";
      if (record.chosenAction === "request_revision") return "so it requested a revision";
      if (record.chosenAction === "stop_escalate") return "so it paused for your input";
      if (record.chosenAction === "allow_once" || record.chosenAction === "accept") {
        return "so it proceeded automatically";
      }
      return "so it applied that choice";
    default:
      return "so it applied that choice";
  }
}

function fallbackSentence(reason: string | null, confidencePct: number | null): string {
  switch (reason) {
    case "flag_off":
      return "Fast decisions were disabled when this ran, so Tamma used its standard rules.";
    case "act_disabled":
      return "Fast decisions acting is turned off, so Tamma used its standard rules.";
    case "point_off":
      return "This decision point is turned off, so Tamma used its standard rules.";
    case "consent_required":
      return "Consent has not been accepted, so Tamma used its standard rules.";
    case "missing_key":
      return "No TypeSafe key is saved, so Tamma used its standard rules.";
    case "oversize_state":
      return "The summary was above the size limit, so nothing was sent and Tamma used its standard rules.";
    case "timeout":
      return "TypeSafe did not answer in time, so Tamma used its standard rules.";
    case "rate_limited":
    case "overloaded":
      return "TypeSafe was temporarily busy, so Tamma used its standard rules.";
    case "unauthorized":
      return "TypeSafe rejected the saved key, so Tamma used its standard rules.";
    case "low_confidence":
      return confidencePct !== null
        ? `Confidence (${confidencePct}%) was below the threshold, so Tamma used its standard rules.`
        : "Confidence was below the threshold, so Tamma used its standard rules.";
    case "uncalibrated_threshold":
    case "missing_threshold":
      return "Thresholds are not calibrated for this action yet, so Tamma used its standard rules.";
    case "ledger_unavailable":
      return "The local record could not be saved, so Tamma used its standard rules.";
    default:
      return "Tamma used its standard rules.";
  }
}

/**
 * Produces a plain-English explanation from a recorded evaluation and its
 * actual outcome (including overrides and blocked P4 safety suggestions).
 */
export function explainDecision(record: DecisionEvaluationRecord): DecisionExplanation {
  const pointLabel = pointLabelOf(record.pointId);
  const evidence = primaryEvidence(record);
  const pct = evidence.confidencePct;
  const pctTag = pct !== null ? ` (${pct}%)` : "";
  const judged = judgmentPhrase(record, evidence);
  const actualModel = formatModelName(record.outcome?.actualModel);
  const selected = selectedOnly(record);
  const judgment = `${judged}${pctTag}`;

  // Blocked P4 safety suggestion: TypeSafe Jev leaned toward running without asking,
  // but deterministic safety policy kept approval or refusal in place.
  const isBlockedP4 =
    record.pointId === "P4" &&
    record.engine === "jev" &&
    (record.outcome?.blockedByPolicy === true ||
      (evidence.rawChoice === "run" &&
        (record.outcome?.actualAction === "ask" || record.outcome?.actualAction === "refuse")));

  if (isBlockedP4) {
    const kept =
      record.outcome?.actualAction === "refuse"
        ? "Tamma's safety rules still refused it."
        : "Tamma's safety rules still required your approval.";
    return {
      pointLabel,
      badge: "Safety rule kept",
      tone: "blocked",
      sentence: `TypeSafe Jev leaned toward running this tool${pctTag}, but ${kept}`,
      confidencePct: pct,
    };
  }

  // Fallback / standard rules path (no Jev opinion or explicit fallback reason).
  const isFallback =
    record.engine !== "jev" ||
    (record.chosenAction === "baseline" &&
      record.mode !== "observe" &&
      record.mode !== "recommend" &&
      record.fallbackReason !== null);

  if (isFallback) {
    return {
      pointLabel,
      badge: "Standard rules",
      tone: "fallback",
      sentence: fallbackSentence(record.fallbackReason, pct),
      confidencePct: pct,
    };
  }

  // Shadow / compare-only mode: TypeSafe answered, Tamma ran standard rules.
  if (record.mode === "observe") {
    const suffix = actualModel
      ? `while Tamma used ${actualModel}.`
      : "while Tamma ran its standard path.";
    return {
      pointLabel,
      badge: "Compared",
      tone: "shadow",
      sentence: selected
        ? i18n.t("fastDecisions.explain.observeSelected", { judgment, model: selected })
        : `Compared in the background: TypeSafe Jev judged this ${judgment}, ${suffix}`,
      confidencePct: pct,
    };
  }

  // Suggestion-only mode: TypeSafe suggested, Tamma kept its standard choice.
  if (record.mode === "recommend" && record.chosenAction === "baseline") {
    const suffix = actualModel
      ? `while Tamma used ${actualModel} (suggestion only).`
      : "while Tamma kept its standard choice.";
    return {
      pointLabel,
      badge: "Suggestion",
      tone: "suggestion",
      sentence: selected
        ? i18n.t("fastDecisions.explain.recommendSelected", { judgment, model: selected })
        : `Suggested ${judgment}, ${suffix}`,
      confidencePct: pct,
    };
  }

  // Applied mode (`act`), with possible override by user or policy.
  if (record.outcome?.overridden) {
    const instead = actualModel
      ? `but Tamma used ${actualModel} instead.`
      : "but a local rule overrode it.";
    return {
      pointLabel,
      badge: "Overridden",
      tone: "blocked",
      sentence: selected
        ? i18n.t("fastDecisions.explain.overriddenSelected", { judgment, model: selected })
        : `Tamma judged this ${judgment}, ${instead}`,
      confidencePct: pct,
    };
  }

  if (record.chosenAction !== "baseline") {
    return {
      pointLabel,
      badge: "Applied",
      tone: "applied",
      sentence:
        record.pointId === "P3" && selected
          ? i18n.t("fastDecisions.explain.appliedSelected", { judgment, model: selected })
          : `Tamma judged this ${judgment}, ${appliedOutcomeClause(record)}.`,
      confidencePct: pct,
    };
  }

  return {
    pointLabel,
    badge: "Standard rules",
    tone: "fallback",
    sentence: fallbackSentence(record.fallbackReason, pct),
    confidencePct: pct,
  };
}
