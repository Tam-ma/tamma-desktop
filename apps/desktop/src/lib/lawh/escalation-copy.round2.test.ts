import { expect, it } from "vitest";
import {
  escalationReason,
  escalationSummary,
  escalationText,
  escalationTitle,
  readEscalation,
} from "./escalation";

const reasons = {
  ReviewUndecidable: "The reviewers couldn’t reach a verdict.",
  BudgetExhausted: "This step reached its work budget.",
  RoundsExhausted: "The latest review still has unresolved issues.",
  ValidationExhausted: "The latest version still has issues that need to be fixed.",
  AmbiguityAboveThreshold: "Tamma needs more information to clarify the request.",
  NeedsPerson: "Tamma needs your guidance to continue.",
};
it.each(Object.entries(reasons))(
  "shows the same plain reason in the summary and prose for %s",
  (code, message) => {
    const context = readEscalation("Gate", { evidence: { outcome: code } });
    expect(escalationReason(context)).toBe(message);
    expect(escalationSummary("Stage plan stopped with error; request a revision or reject.", context)).toBe(
      message,
    );
    expect(escalationText("Outcome: " + code)).toBe("Outcome: " + message);
  },
);
it("merges prior details, rejects impossible counts and removes duplicate findings", () => {
  const previous = readEscalation("Review", {
    id: "review",
    review_id: "rev",
    evidence: {
      valid_reviews: 1,
      reviewers: 2,
      open_disagreement: ["A", { message: "B", proposed_action: "B" }],
      issues: [{ summary: "C", proposedAction: "Check" }],
    },
  });
  const next = readEscalation("New", { evidence: { valid_reviews: 3, reviewers: 2 } }, "", previous);
  expect(next).toMatchObject({
    issues: ["C\nCheck", "A", "B"],
    reviewKind: "diff",
    reviewId: "rev",
    reviews: { valid: 1, expected: 2 },
  });
  expect(escalationReason(next)).toContain("1 of 2");
  expect(escalationTitle("Escalated: inspect")).toBe("Inspect");
  expect(escalationSummary("Stage review asks: old", { ...next, question: "Which tests?" })).toBe("Which tests?");
  expect(escalationSummary("", readEscalation("", {}))).toBe(reasons.NeedsPerson);
});
it("preserves a human-readable task reason when structured evidence is absent", () => {
  const context = readEscalation("Review", {}, "BudgetExhausted while checking examples");
  expect(escalationReason(context)).toBe(reasons.BudgetExhausted + " while checking examples");
});

it("keeps raw OUTPUT.NOT_JSON parser errors off the main escalation card and rewrites legacy summaries", () => {
  const context = readEscalation(
    "Review needs your input",
    {
      kind: "lifecycle",
      id: "wf-1:diff_review-r10:g4",
      evidence: {
        can_accept: false,
        violations: [
          {
            code: "OUTPUT.NOT_JSON",
            message: "The reply has no JSON object. Reply with the document body as one JSON object, with no text before or after it.",
            pointer: "",
            repairable: true,
          },
        ],
      },
    },
    "ValidationExhausted",
  );
  expect(context.issues).toEqual([]);
  expect(context.technicalDetails).toEqual([
    "The reply has no JSON object. Reply with the document body as one JSON object, with no text before or after it.",
  ]);
  const summary = escalationSummary(
    "Stage diff_review-r10 could not produce a valid change. Request a revision or reject.",
    context,
  );
  expect(summary).not.toContain("diff_review-r10");
  expect(summary).not.toContain("JSON object");
  expect(summary).toContain("usable review");
});
