import { afterEach, describe, expect, it } from "vitest";
import { i18n } from "../i18n/i18n.svelte";
import {
  DECISION_MODULE_POINT_ID,
  DECISION_POINT_IDS,
  explainDecision,
  formatModelName,
  type DecisionAnswer,
  type DecisionEvaluationRecord,
  type DecisionPointId,
} from "./fast-decisions";

function evaluation(fields: Partial<DecisionEvaluationRecord>): DecisionEvaluationRecord {
  return {
    id: "evaluation",
    at: 1,
    correlationId: null,
    pointId: "P1",
    mode: "act",
    answers: {},
    chosenAction: "baseline",
    engine: "jev",
    fallbackReason: null,
    model: null,
    latencyMs: 20,
    inputTokens: 12,
    costUsd: 0,
    ...fields,
  };
}

const scenarios = {
  P1: [
    ["propose_work", "a request to start work", "proposed the work for your approval"],
    ["answer", "a direct question", "replied without starting work"],
    ["settings", "a settings change", "replied without starting work"],
  ],
  P2: [
    ["plan", "clear enough to plan", "moved straight to planning"],
    ["clarify", "missing key details", "asked a clarifying question first"],
    ["escalate", "in need of closer review", "asked for your guidance"],
  ],
  P3: [
    ["small", "a small change", "picked your smaller model"],
    ["large", "a larger change", "picked your larger model"],
  ],
  P4: [["ask", "a tool call that warrants asking first", "asked for your approval"]],
  P5: [
    ["accept_nits", "minor review notes only", "skipped an extra review round"],
    ["review_again", "blocking review feedback", "scheduled another review"],
  ],
  P6: [
    ["retry_once", "a temporary error", "retried once"],
    ["ask", "an error that needs your input", "asked how you want to continue"],
    ["stop", "a permanent failure", "paused the work"],
  ],
  P7: [
    ["notify", "worth a notification now", "sent a notification"],
    ["quiet", "something that can wait quietly", "kept quiet"],
  ],
  decision_module: [
    ["escalate", "a borderline action that warrants asking first", "asked for your approval"],
    ["deny", "an action to block", "blocked the action"],
    ["reject", "an action to block", "blocked the action"],
    ["request_revision", "a submission that needs revision", "requested a revision"],
    ["stop_escalate", "a failure that needs your input", "paused for your input"],
    ["allow_once", "a routine action within your automation level", "proceeded automatically"],
    ["accept", "a routine action within your automation level", "proceeded automatically"],
    ["proceed", "a routine action within your automation level", "applied that choice"],
  ],
} satisfies Record<DecisionPointId | typeof DECISION_MODULE_POINT_ID, [string, string, string][]>;

for (const pointId of [...DECISION_POINT_IDS, DECISION_MODULE_POINT_ID] as const) {
  describe(pointId, () => {
    it.each(scenarios[pointId])(
      "explains the judgment and recorded effect of %s",
      (chosenAction, judgment, effect) => {
        const result = explainDecision(evaluation({ pointId, chosenAction }));
        expect(result).toMatchObject({ tone: "applied", badge: "Applied", confidencePct: null });
        expect(result.sentence).toContain(judgment);
        expect(result.sentence).toContain(effect);
      },
    );
  });
}

function choice(name: string, confidence = 0.72, probabilities: Record<string, number> = {}): DecisionAnswer {
  return { type: "choice", choice: name, confidence, probabilities };
}

it.each([
  ["P1", "unknown", "a chat request"],
  ["P2", "unknown", "a clarity check"],
  ["P3", "unknown", "a task size check"],
  ["P4", "unknown", "a tool safety check"],
  ["P4", "refuse", "a high-risk tool call"],
  ["P4", "run", "a routine tool call"],
  ["P5", "nit", "minor review notes only"],
  ["P5", "blocking", "blocking review feedback"],
  ["P5", "other", "review feedback"],
  ["P6", "transient-retry", "a temporary error"],
  ["P6", "needs-user", "an error that needs your input"],
  ["P6", "other", "a failure check"],
  ["P7", "other", "something that can wait quietly"],
  ["decision_module", "other", "a borderline decision"],
  ["new_point", "other", "a quick decision"],
])("compares %s evidence %s without claiming it was applied", (pointId, label, judgment) => {
  const result = explainDecision(evaluation({ pointId, mode: "observe", answers: { intent: choice(label) } }));
  expect(result).toMatchObject({ tone: "shadow", confidencePct: 72 });
  expect(result.sentence).toContain(judgment + " (72%), while Tamma ran its standard path");
});

it.each([
  ["flag_off", "disabled when this ran"],
  ["act_disabled", "acting is turned off"],
  ["point_off", "point is turned off"],
  ["consent_required", "Consent has not been accepted"],
  ["missing_key", "No TypeSafe key is saved"],
  ["oversize_state", "nothing was sent"],
  ["timeout", "did not answer in time"],
  ["rate_limited", "temporarily busy"],
  ["overloaded", "temporarily busy"],
  ["unauthorized", "rejected the saved key"],
  ["low_confidence", "Confidence was below"],
  ["uncalibrated_threshold", "not calibrated"],
  ["missing_threshold", "not calibrated"],
  ["ledger_unavailable", "local record could not be saved"],
  ["future_reason", "Tamma used its standard rules"],
])("describes the recorded fallback %s", (fallbackReason, reason) => {
  const result = explainDecision(evaluation({ fallbackReason }));
  expect(result).toMatchObject({ tone: "fallback", badge: "Standard rules" });
  expect(result.sentence).toContain(reason);
});

it("chooses evidence by the question answered, rather than the order of batched answers", () => {
  const answers = {
    extra: choice("wrong", 0),
    choice: choice("accept", 0.1, { accept: 0.87 }),
    other: choice("irrelevant", 0.99),
    escalate: choice("ask", 0.92),
  };
  const record = evaluation({ pointId: "decision_module", answers });
  const proceed = explainDecision({ ...record, chosenAction: "accept" });
  expect(proceed.confidencePct).toBe(87);
  expect(proceed.sentence).toContain("proceeded automatically");
  const escalate = explainDecision({ ...record, chosenAction: "escalate" });
  expect(escalate.confidencePct).toBe(92);
  expect(escalate.sentence).toContain("asked for your approval");
});

it.each([
  ["P2", 1.5, "clear enough to plan"],
  ["P2", 2, "a clarity check"],
  ["P3", 1.5, "a small change"],
  ["P3", 1.6, "a larger change"],
] as const)("explains %s's comparison at score %s", (pointId, score, expected) => {
  const record = evaluation({
    pointId,
    mode: "observe",
    answers: { complexity: { type: "score", score, confidence: 0.725, probabilities: {} } },
    outcome: { actualModel: "vendor/gpt-5-mini" },
  });
  expect(explainDecision(record).sentence).toContain(expected + " (73%), while Tamma used GPT-5 mini.");
});

it.each([
  [0.25, 75, "something that can wait quietly"],
  [0.6, 60, "worth a notification now"],
] as const)(
  "reports confidence on the selected side of a binary judgment at %s",
  (noul, confidencePct, judgment) => {
    const result = explainDecision(
      evaluation({ pointId: "P7", mode: "recommend", answers: { notify_now: { type: "noul", noul } } }),
    );
    expect(result).toMatchObject({ confidencePct, tone: "suggestion" });
    expect(result.sentence).toContain(judgment);
  },
);

it("says what was selected and never claims the selected model ran when nothing was reported", () => {
  const p3 = evaluation({
    pointId: "P3",
    answers: { complexity: { type: "score", score: 1.5, confidence: 0.725, probabilities: {} } },
    outcome: { selectedModel: "claude-haiku_4" },
  });
  const unknown = "the model that ran was not reported";
  const sentences = [
    explainDecision({ ...p3, chosenAction: "small" }).sentence,
    explainDecision({ ...p3, mode: "observe" }).sentence,
    explainDecision({ ...p3, mode: "recommend" }).sentence,
    explainDecision({ ...p3, outcome: { ...p3.outcome, overridden: true } }).sentence,
  ];
  for (const sentence of sentences) {
    expect(sentence).toContain("selected Claude Haiku");
    expect(sentence).toContain(unknown);
    expect(sentence).not.toContain("used Claude Haiku");
  }
  // A reported model is the one that ran; the selection is then not mentioned.
  const reported = explainDecision({
    ...p3,
    chosenAction: "small",
    outcome: { selectedModel: "claude-haiku_4", actualModel: "claude-opus_4" },
  }).sentence;
  expect(reported).toContain("used Claude Opus");
  expect(reported).not.toContain("Haiku");
  expect(reported).not.toContain(unknown);
});

describe("in Arabic", () => {
  afterEach(() => {
    i18n.setLocale("en");
    i18n.setExperimental([]);
    localStorage.clear();
  });

  it("says what was selected and that the model that ran is unknown", () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    const p3 = evaluation({ pointId: "P3", chosenAction: "small", outcome: { selectedModel: "claude-haiku_4" } });
    const unknown = "ولم يُبلَّغ عن النموذج الذي عمل فعلًا";
    for (const mode of ["act", "observe", "recommend"] as const) {
      const sentence = explainDecision({ ...p3, mode, chosenAction: mode === "act" ? "small" : "baseline" }).sentence;
      expect(sentence).toContain("اختار");
      expect(sentence).toContain("Claude Haiku");
      expect(sentence).toContain(unknown);
    }
    expect(explainDecision({ ...p3, outcome: { ...p3.outcome, overridden: true } }).sentence).toContain(unknown);
  });
});

it("uses recorded facts to distinguish refusal, local overrides, model substitutions, and low confidence", () => {
  const record = evaluation({ pointId: "P4", answers: { disposition: choice("run") } });
  expect(explainDecision({ ...record, outcome: { actualAction: "refuse" } }).sentence).toContain(
    "still refused it",
  );
  expect(explainDecision({ ...record, outcome: { actualAction: "ask" } }).sentence).toContain(
    "still required your approval",
  );
  expect(explainDecision({ ...record, outcome: { overridden: true } }).sentence).toContain(
    "a local rule overrode it",
  );
  expect(
    explainDecision({ ...record, outcome: { overridden: true, actualModel: "Claude Opus" } }).sentence,
  ).toContain("used Claude Opus instead");
  expect(
    explainDecision({ ...record, mode: "recommend", outcome: { actualModel: "Claude Opus" } }).sentence,
  ).toContain("used Claude Opus (suggestion only)");
  expect(
    explainDecision({
      ...record,
      pointId: "P3",
      chosenAction: "small",
      outcome: { actualModel: "claude-haiku_4" },
    }).sentence,
  ).toContain("used Claude Haiku");
  expect(explainDecision({ ...record, fallbackReason: "low_confidence" }).sentence).toContain("Confidence (72%)");
  expect(explainDecision(record).tone).toBe("fallback");
  expect(explainDecision({ ...record, pointId: "new_point", chosenAction: "future" })).toMatchObject({
    pointLabel: "new_point",
    tone: "applied",
  });
});

it.each([
  [null, null],
  [" ", null],
  ["Provider Model", "Provider Model"],
  ["vendor/local-build", "local-build"],
])("formats model name %s", (raw, expected) => expect(formatModelName(raw)).toBe(expected));

// Regression guard (fixed on main): previously the applied P4 sentence always reports asking for approval, even for an actual refusal.
it("reports the refusal when both the P4 judgment and actual action refuse a tool call", () => {
  const record = evaluation({ pointId: "P4", chosenAction: "refuse", outcome: { actualAction: "refuse" } });
  expect(explainDecision(record).sentence).toMatch(/refused|blocked/i);
});
