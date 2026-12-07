import { expect, it } from "vitest";
import {
  decisionDetailRows,
  extractDocumentView,
  formatDecisionHeader,
  humanizePlanText,
  readableOutput,
} from "./document-view";
import { normalizeLawhDecision } from "./decisions";

it.each([
  [" WT-123 ", "Change in Repo"],
  ["diff:patch", "Change in Repo"],
  ["doc-abcdef", "Repo · Design"],
  ["  ", "Repo · Design"],
  ["Human title", "Repo · Human title"],
  ["Repo guide", "Repo guide"],
  [1, "Repo · Design"],
  [[], "Repo · Design"],
  [null, "Repo · Design"],
  [{ title: "Opaque? No" }, "Repo · Opaque? No"],
  [{ label: "Repo guide" }, "Repo guide"],
  [{ name: "Task" }, "Repo · Task"],
  [{ kind: "document", revision: "5" }, "Repo · Document (revision 5)"],
  [{ kind: "document" }, "Repo · Document"],
  [{ kind: "worktree_diff" }, "Change in Repo"],
  [{ id: "wt-changed" }, "Change in Repo"],
  [{ id: "README" }, "Repo · README"],
  [{ id: "task-123", title: "doc-123" }, "Change in Repo"],
] as const)("formats the decision header for subject %j", (subject, expected) => {
  expect(formatDecisionHeader({ title: "gate", documentType: "design", documentBody: { subject } }, "Repo")).toBe(
    expected,
  );
});

it("uses document title, type and project fallbacks when the subject is absent", () => {
  const decision = { title: "gate", documentBody: { title: "Repo design" } };
  expect(formatDecisionHeader(decision, "Repo")).toBe("Repo design");
  expect(
    formatDecisionHeader({ ...decision, documentBody: { title: "doc-abc" }, documentType: "review" }, ""),
  ).toBe("Proposed change");
  expect(formatDecisionHeader({ ...decision, documentBody: {}, documentType: "test_spec" }, "")).toBe("Test plan");
  expect(formatDecisionHeader({ title: "" }, "")).toBe("");
});

it("formats structured fields recursively and keeps scalars and unknown dependency names", () => {
  const body = {
    overview: "Review",
    markdown: "Read first",
    tasks: [
      null,
      { description: "Scan" },
      { id: "T1", title: "Verify", files: ["a.ts", "", 5], test_intent: "Run tests", depends_on: ["external"] },
    ],
    addressedComments: [
      { questionId: "row", severity: "low", statement: "Change", mitigation: "Recheck" },
      { rationale: "Record the reason" },
      0,
      false,
      null,
      { nested: { expected: "Ready" }, skip: [] },
    ],
    verdict: "request_changes",
    extra: { detail: "See notes" },
    empty: [{}, null],
    count: 0,
    approved: false,
    blank: " ",
    missing: null,
  };
  const output = readableOutput(JSON.stringify({ body }));
  for (const text of [
    "Review",
    "Read first",
    "1. Scan",
    "2. Verify",
    "a.ts",
    "Run tests",
    "depends on 'external'",
    "Review replies",
    "row: low: Change — Recheck",
    "Record the reason",
    "nested: Ready",
    "request changes",
    "See notes",
    "• 0",
    "• false",
  ]) {
    expect(output).toContain(text);
  }
  expect(output).not.toContain("Empty");
  expect(extractDocumentView(null)).toBeNull();
  expect(extractDocumentView({ tasks: [{}, null] })).toBeNull();
  expect(readableOutput("{}")).toBe("{}");
  expect(readableOutput("{partial", true)).toBe("");
  expect(readableOutput("{partial")).toBe("{partial");
});

it("rewrites known quoted fields, leaves identifiers inside paths alone and formats dependency lists", () => {
  const titles = { T1: "Build", T2: "Verify", T12: "Package", unused: "", "": "Ignored" };
  expect(humanizePlanText('"T1". Then T12.files. See T2. See T1extra and /src/T1.ts.', titles)).toBe(
    "'Build'. Then files for 'Package'. See 'Verify'. See T1extra and /src/T1.ts.",
  );
  expect(humanizePlanText("T1.description. 'T2.testIntent'!", titles)).toBe(
    "Description of 'Build'. Checks for 'Verify'!",
  );
  expect(humanizePlanText("depends_on: [one,two]; dependsOn: 'Build'; depends_on: [ , ]")).toBe(
    "depends on 'one', 'two'; depends on 'Build'; depends on",
  );
  expect(humanizePlanText("id.T1 T1.ts 'T1'x T1/test.")).toBe("id.T1 T1.ts 'T1'x T1/test.");
});

it("keeps opaque subject identifiers in technical details and truncates long revisions", () => {
  const base = normalizeLawhDecision({ decisionId: "gate" })!;
  for (const [subject, value] of [
    ["doc-abcd", "doc-abcd"],
    [{ id: "part" }, "part"],
    [{ id: "part", revision: "12345678901234" }, "part@123456789012"],
  ] as const) {
    expect(decisionDetailRows({ ...base, documentBody: { subject } })).toContainEqual({ label: "Subject", value });
  }
  expect(decisionDetailRows({ ...base, id: "", documentBody: { subject: {} } })).toEqual([]);
});

it("uses field names only as complete references and drops empty structured sections", () => {
  const names = { A1: "Prepare", name: "Human title" };
  expect(humanizePlanText("A1.files", names)).toBe("Files for 'Prepare'");
  expect(humanizePlanText("A1.filesystem 'A1'x name", names)).toBe("A1.filesystem 'A1'x name");
  expect(humanizePlanText("", names)).toBe("");
  expect(formatDecisionHeader({ title: "gate", documentBody: { title: "Guide" } }, "")).toBe("Guide");
  expect(formatDecisionHeader({ title: "gate", documentBody: { title: "Guide" } }, "Repo")).toBe("Repo · Guide");
  const view = extractDocumentView(
    {
      tasks: [{ id: "only-id" }],
      subject: " ",
      extra: {},
      instructions: "See A1.",
      notes: ["  ", "A1", ["ignore"]],
      rationale: { nested: "context" },
    },
    { stepTitles: names },
  )!;
  expect(view.tasks[0]?.title).toBe("'only-id'");
  expect(view.sections).toContainEqual({ heading: "Notes", items: ["'Prepare'"] });
  expect(view.sections).toContainEqual({ heading: "Instructions", items: ["See 'Prepare'."] });
  expect(view.sections.map((s) => s.heading)).not.toContain("Extra");
  expect(view.sections.map((s) => s.heading)).not.toContain("Subject");
  expect(extractDocumentView({ subject: "wt-abc" })?.sections).toEqual([
    { heading: "Subject", items: ["Proposed change"] },
  ]);
});
