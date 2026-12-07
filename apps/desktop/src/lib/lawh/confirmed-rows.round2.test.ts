import { expect, it } from "vitest";
import { clarificationQuestions } from "./clarification";
import { normalizeLawhDecision, normalizeLawhDecisionList } from "./decisions";

it("preserves question identity, order and optional impact while excluding incomplete questions", () => {
  for (const value of [null, 1, [], { questions: "none" }]) expect(clarificationQuestions(value)).toEqual([]);
  expect(
    clarificationQuestions({
      questions: [
        null,
        [],
        false,
        {},
        { questionId: "only-id" },
        { question: "Only text" },
        { questionId: " q2 ", question: " Second? " },
        { questionId: "q1", question: "First?", impact: "high" },
      ],
    }),
  ).toEqual([
    { id: "q2", text: "Second?", impact: null },
    { id: "q1", text: "First?", impact: "high" },
  ]);
});

it.each([
  ["open", 2, "a", null, "pending"],
  ["withdrawn", 2, "a", null, "decided"],
  ["stale", 2, "a", null, "pending"],
  ["future", 2, "a", null, "pending"],
  ["answered", 1, "a", null, "pending"],
  ["answered", 2, null, null, "pending"],
  ["answered", 2, "a", "a", "decided"],
  ["answered", null, "b", "b", "decided"],
])(
  "locks only an answer on the current revision (%s, %s, %s)",
  (status, effectiveRevision, effectiveOption, lockedOption, state) => {
    expect(
      normalizeLawhDecision({ decisionId: "d", revision: 2, effectiveRevision, effectiveOption, status }),
    ).toMatchObject({ status: state, lockedOption });
  },
);

it("updates confirmed votes on an inbox refresh while preserving metadata and unreported options", () => {
  const prior = normalizeLawhDecision(
    {
      decisionId: "d",
      projectId: "p",
      pageId: "page",
      key: "gate",
      threshold: 3,
      revision: 2,
      answerSeq: 4,
      wording: {
        question: "Where?",
        context: "Pick a route",
        options: [
          {},
          { id: "bad" },
          { label: "Missing id" },
          { id: "a", label: "A", detail: "Primary", recommended: true },
          { id: "b", label: "B" },
        ],
      },
      votes: { a: 2, b: 1 },
    },
    undefined,
    100,
  )!;
  const result = normalizeLawhDecisionList(
    { items: [null, {}, { decisionId: "d", votes: { a: 3.7, b: -1, c: null } }] },
    [{ ...prior, workspace: "local", contentUrl: "https://example.invalid/page" }],
    200,
  );
  expect(result).toEqual([
    {
      ...prior,
      workspace: "local",
      contentUrl: "https://example.invalid/page",
      options: [
        { id: "a", label: "A", votes: 3, recommended: true, detail: "Primary" },
        { id: "b", label: "B", votes: 1, recommended: false },
      ],
    },
  ]);
  expect(normalizeLawhDecisionList({ decisions: [{ decisionId: "new", key: "gate" }] })[0]?.title).toBe("gate");
  expect(normalizeLawhDecisionList({ items: [{ decisionId: "untitled" }] })[0]?.title).toBe("untitled");
});
