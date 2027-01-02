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
it("humanizes #690 raw validator messages, PascalCase titles, and raw stage_ids while keeping diagnostics for Details", () => {
  expect(escalationTitle("TestSpec needs your input")).toBe("Test plan needs your input");
  expect(escalationTitle("AmbiguityAssessment needs your decision")).toBe("Clarity check needs your decision");
  const rawViolation = {
    code: "ASKED.EXACT_STRING_CHANGED",
    pointer: "",
    repairable: true,
    message:
      'AC-23 gives the exact string "test/", character for character, but the document says "The cells go through toSheetFile...". Write it exactly as given (the same spaces, quotes and symbols), and compare it exactly in tests: no normalising, trimming or loose matching.',
  };
  const tooBigViolation = {
    code: "SHAPE.TOO_BIG",
    pointer: "/tasks/2/testIntent",
    repairable: true,
    message: "expected at most 2000 characters (got 2118)",
  };
  const context = readEscalation(
    "TestSpec needs your input",
    {
      id: "wf-1:test_spec:g1",
      kind: "lifecycle",
      evidence: {
        can_accept: true,
        violations: [rawViolation, tooBigViolation],
      },
    },
    "ValidationExhausted",
  );
  expect(
    escalationSummary(
      "Stage test_spec could not produce a test plan that passes every check. Approve its latest draft as it is, request a revision or reject.",
      context,
    ),
  ).toBe(
    "The test plan stage could not produce a test plan that passes every check. Approve its latest draft as it is, request a revision or reject.",
  );
  expect(context.issues).toEqual([
    'The draft does not match the exact wording "test/" required by AC-23.',
    "A section of the draft exceeded the maximum allowed length and needs to be shortened.",
  ]);
  for (const issue of context.issues) {
    expect(issue).not.toContain("character for character");
    expect(issue).not.toContain("Write it exactly as given");
    expect(issue).not.toContain("/tasks/2/testIntent");
  }
  expect(context.technicalDetails).toEqual([
    `ASKED.EXACT_STRING_CHANGED: ${rawViolation.message}`,
    "SHAPE.TOO_BIG (/tasks/2/testIntent): expected at most 2000 characters (got 2118)",
  ]);

  // Embedded quotes inside exact strings and `): "` inside a document clause are handled cleanly.
  const embeddedAndAnchored = readEscalation(
    "Plan needs your input",
    {
      id: "wf-1:plan:g1",
      kind: "lifecycle",
      evidence: {
        violations: [
          {
            code: "ASKED.EXACT_STRING_CHANGED",
            pointer: "",
            message:
              'AC-1 gives the exact string "data-testid="sort-a-z"", character for character, but the document says "sort-az". Write it exactly as given.',
          },
          {
            code: "ASKED.ITEM_CONTRADICTED",
            pointer: "",
            message:
              'the document says "note (legacy): "not supported"", but the person asked for ASK-5 (your message m1): "Sort buttons work". Only the person drops an asked item.',
          },
          {
            code: "ASKED.ITEM_UNCLEAR",
            pointer: "",
            message:
              'the document says "sorting (old): "is not supported"", and the person asked for ASK-5 (your message m1): "Sort buttons work". If that line leaves the item out, deliver the item and remove the line.',
          },
        ],
      },
    },
    "ValidationExhausted",
  );
  expect(embeddedAndAnchored.issues).toEqual([
    'The draft does not match the exact wording "data-testid="sort-a-z"" required by AC-1.',
    'The draft marks something you asked for as out of scope or unsupported: "Sort buttons work".',
    'A line in the draft may leave out something you asked for: "Sort buttons work".',
  ]);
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
    "OUTPUT.NOT_JSON: The reply has no JSON object. Reply with the document body as one JSON object, with no text before or after it.",
  ]);
  const summary = escalationSummary(
    "Stage diff_review-r10 could not produce a valid change. Request a revision or reject.",
    context,
  );
  expect(summary).not.toContain("diff_review-r10");
  expect(summary).not.toContain("JSON object");
  expect(summary).toContain("usable review");

  // Also keeps evidence.technical_details under technicalDetails without exposing them as issues.
  const structured = readEscalation(
    "Review needs your input",
    {
      kind: "lifecycle",
      id: "wf-1:diff_review-r10:g4",
      evidence: {
        can_accept: false,
        reason: "The review model did not return a usable review after trying all available accounts. Request a revision to try again, or reject to stop.",
        violations: [],
        plain_issues: [],
        technical_details: [
          {
            code: "OUTPUT.NOT_JSON",
            message: "The reply has no JSON object.",
            pointer: "",
            repairable: true,
          },
        ],
      },
    },
    "ValidationExhausted",
  );
  expect(structured.issues).toEqual([]);
  expect(structured.technicalDetails).toEqual(["OUTPUT.NOT_JSON: The reply has no JSON object."]);
});
