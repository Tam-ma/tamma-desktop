import { expect, it } from "vitest";
import {
  buildEditApprovalPreview,
  computeUnifiedDiff,
  flattenEditPreview,
  relativizeProjectPath,
} from "./edit-preview";

it("reads a multi-file diff with create, edit and delete records into the rows shown on the card", () => {
  const patch = [
    "diff --git a/new b/new",
    "--- /dev/null",
    "+++ b/new",
    "@@ -0,0 +1 @@",
    "+created",
    "diff --git a/edit b/edit",
    "--- a/edit",
    "+++ b/edit",
    "@@ -1,2 +1,2 @@",
    " same",
    "-old",
    "+new",
    "diff --git a/gone b/gone",
    "--- a/gone",
    "+++ /dev/null",
    "-removed",
  ].join("\r\n");
  const preview = buildEditApprovalPreview("patch", { input: patch })!;
  expect(preview.files.map((f) => [f.path, f.action, f.additions, f.deletions])).toEqual([
    ["new", "write", 1, 0],
    ["edit", "edit", 1, 1],
    ["gone", "delete", 0, 1],
  ]);
  expect(flattenEditPreview(preview).filter((row) => row.kind === "ctx")).toMatchObject([
    { fileIndex: 1, text: "same" },
  ]);
});

it("shows a moved edit at its destination and retains deleted files even without hunks", () => {
  const preview = buildEditApprovalPreview(
    "apply_patch",
    [
      "*** Move to: unused",
      "*** Update File: before",
      "*** Move to: after",
      "@@ header",
      " context",
      "-old",
      "+new",
      "*** Delete File: gone",
    ].join("\n"),
  )!;
  expect(preview.files.map((f) => [f.path, f.action])).toEqual([
    ["after", "edit"],
    ["gone", "delete"],
  ]);
  expect(preview).toMatchObject({ totalAdditions: 1, totalDeletions: 1, summaryPath: "after (+1 more)" });
});

it("reports the complete hunk for large replacements and finds common lines within small edits", () => {
  const text = (prefix: string) => Array.from({ length: 450 }, (_, i) => prefix + i).join("\n");
  const lines = computeUnifiedDiff(text("old"), text("new"));
  expect(lines.filter((l) => l.kind === "del")).toHaveLength(450);
  expect(lines.filter((l) => l.kind === "add")).toHaveLength(450);
  expect(lines[0]).toEqual({ kind: "hunk", text: "@@ -1,450 +1,450 @@" });
  expect(lines.at(-1)).toEqual({ kind: "add", text: "new449" });
  const reordered = computeUnifiedDiff("a\nb\nc\nd", "x\na\nc\ny\nd");
  expect(reordered.filter((l) => l.kind === "ctx").map((l) => l.text)).toEqual(["a", "c", "d"]);
});

it.each([null, undefined, 1, [], " ", "{broken", { edits: [] }, { path: "path", edits: [], diff: "not a patch" }])(
  "declines to present unsupported input as a file change (%j)",
  (input) => expect(buildEditApprovalPreview("Edit", input)).toBeNull(),
);

it("reads valid edits from a mixed legacy batch and uses the supplied working directory", () => {
  const preview = buildEditApprovalPreview(
    "Edit",
    JSON.stringify({
      cwd: "C:\\WORK",
      path: "c:/work/a",
      edits: [
        null,
        [],
        false,
        {},
        { oldText: "x" },
        { newText: "y" },
        { TargetContent: "x", ReplacementContent: "y" },
      ],
    }),
  )!;
  expect(preview).toMatchObject({ summaryPath: "a", totalAdditions: 1, totalDeletions: 1 });
});

it("reduces host paths to the repository root, marker or basename", () => {
  expect(relativizeProjectPath("  ")).toBe("");
  expect(relativizeProjectPath("/repo/demo", { cwd: "/repo/demo" })).toBe("demo");
  expect(relativizeProjectPath("/hidden/DEMO/other/file", { projectName: "/demo/" })).toBe("other/file");
  expect(relativizeProjectPath("/hidden/repository/file", { projectName: "///", projectRoot: "/" })).toBe("file");
  expect(relativizeProjectPath("/hidden/path/src/feature/file", { projectName: "other" })).toBe(
    "src/feature/file",
  );
});

it("formats pure additions, pure deletions and unchanged replacements with the right hunk ranges", () => {
  expect(computeUnifiedDiff("", "one", 0)).toEqual([
    { kind: "hunk", text: "@@ -1,0 +1,1 @@" },
    { kind: "add", text: "one" },
  ]);
  expect(computeUnifiedDiff("one", "", 0)).toEqual([
    { kind: "hunk", text: "@@ -1,1 +1,0 @@" },
    { kind: "del", text: "one" },
  ]);
  expect(computeUnifiedDiff("same\r\n", "same\n")).toEqual([]);
  expect(
    buildEditApprovalPreview("Edit", { path: "a", edits: [{ oldText: "same", newText: "same" }] }),
  ).toMatchObject({ totalAdditions: 0, totalDeletions: 0, files: [{ path: "a", lines: [] }] });
});
it("accepts content aliases from custom editors and ignores free-form text from unrelated tools", () => {
  for (const field of ["content", "contents"]) {
    expect(buildEditApprovalPreview("custom", { path: "file.md", [field]: "contents" })?.files[0]).toMatchObject({
      path: "file.md",
      action: "write",
      lines: [{ kind: "add", text: "contents" }],
    });
  }
  expect(buildEditApprovalPreview("custom", { path: "file.md", text: "a description" })).toBeNull();
});
it("skips preamble and metadata outside diff lines", () => {
  for (const patch of [
    "note\n*** Add File: file.md\nmetadata\n+added\n",
    "note\n--- /dev/null\n+++ b/file.md\nmetadata\n+added\n",
  ])
    expect(buildEditApprovalPreview("patch", patch)?.files).toMatchObject([
      { path: "file.md", lines: [{ kind: "add", text: "added" }] },
    ]);
  expect(relativizeProjectPath("/project/doc", { cwd: "/other-project" })).toBe("doc");
  expect(relativizeProjectPath("/workspace/project/", { projectName: "project" })).toBe("project");
});

it("keeps a malformed deletion separate from the following correctly identified file", () => {
  const preview = buildEditApprovalPreview(
    "patch",
    ["+++ /dev/null", "-discarded", "--- a/old.md", "+++ b/new.md", "+kept"].join("\n"),
  )!;
  expect(preview.files.map((f) => [f.path, f.action, f.deletions])).toEqual([
    ["null", "delete", 1],
    ["new.md", "edit", 0],
  ]);
});

// Regression guard (fixed on main): previously the root directory has no basename, so the approval path formatter returns the absolute input.
it("omits the absolute root from the project's relative-path field", () => {
  expect(relativizeProjectPath("/")).not.toMatch(/^\//);
});
