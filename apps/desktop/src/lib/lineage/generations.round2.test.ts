import { expect, it } from "vitest";
import { normalizeDocuments } from "../connectors/model";
import { exportMarkdown, generations, normalizeLineage, ringPhase, typeName } from "./model";

function doc(id: string, inputs: string[], revision = 1, lineageId = id) {
  return { envelope: { documentId: id, documentType: "plan", revision, lineageId, inputIds: inputs } };
}
it("sorts unrelated heads by ID, keeps the newest revision and tolerates missing or cyclic inputs", () => {
  const docs = normalizeDocuments({
    documents: [
      doc("z", ["missing"]),
      doc("a", []),
      doc("z-old", [], 0, "z"),
      doc("loop", ["loop"]),
      doc("review", ["z-old", "a"]),
    ],
  });
  expect(generations(docs).map((col) => col.map((d) => d.id))).toEqual([
    ["a", "z"],
    ["loop", "review"],
  ]);
  const exported = exportMarkdown("ISSUE", docs);
  expect(exported).toContain("inputs: `z-old`, `a`");
  expect(exported).not.toContain("**Plan** `z-old`");
});
it("retains unknown kind names and incomplete transition timestamps", () => {
  expect(typeName("new_kind")).toBe("new_kind");
  expect(
    normalizeLineage({ document: doc("plan", []), transitions: [{ from: false, at: "invalid" }] })?.transitions,
  ).toEqual([{ from: null, at: null, to: "", reason: "" }]);
  expect(ringPhase("reviewed")).toBe("in-review");
  expect(ringPhase("unrecognized")).toBe("validating");
});
it("rejects missing primary documents and preserves rejected and escalated lifecycle states in the export", () => {
  expect(normalizeLineage({ document: { state: "draft" } })).toBeNull();
  const docs = normalizeDocuments({
    documents: [
      { ...doc("review", []), state: "rejected" },
      { ...doc("plan", []), state: "escalated" },
    ],
  });
  const output = exportMarkdown("ISSUE", docs);
  expect(output).toMatch(/`review`.*revising/);
  expect(output).toMatch(/`plan`.*escalated/);
});
