import { cleanup, render, screen } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import {
  EDIT_PREVIEW_MAX_LINES,
  buildEditApprovalPreview,
  relativizeProjectPath,
} from "./edit-preview";
import { normalizeTurnPage } from "../usage/provider-setup";
import ApprovalCard from "../components/canvas/ApprovalCard.svelte";

afterEach(() => {
  cleanup();
});

describe("relativizeProjectPath", () => {
  it("strips managed worktree paths on POSIX and Windows", () => {
    expect(
      relativizeProjectPath("/home/runner/.tamma/worktrees/repo-8f3a/wf-019abc/src/pagination.js"),
    ).toBe("src/pagination.js");
    expect(
      relativizeProjectPath("D:\\work\\.tamma\\worktrees\\repo-1\\wf-2\\test\\page.test.js"),
    ).toBe("test/page.test.js");
    expect(
      relativizeProjectPath("/work/projects/shop-utils/src/index.ts", {
        projectRoot: "/work/projects/shop-utils",
      }),
    ).toBe("src/index.ts");
    expect(
      relativizeProjectPath("/Volumes/Disk/demo/shop-utils/README.md", {
        projectName: "shop-utils",
      }),
    ).toBe("README.md");
  });

  it("never leaks absolute host directories when root is unknown", () => {
    const rel = relativizeProjectPath("/private/var/folders/xx/yy/unknown/src/utils/math.ts");
    expect(rel).toBe("src/utils/math.ts");
    expect(rel.startsWith("/")).toBe(false);

    const base = relativizeProjectPath("/private/var/folders/xx/yy/notes.txt");
    expect(base).toBe("notes.txt");
    expect(base.startsWith("/")).toBe(false);
  });
});

describe("buildEditApprovalPreview", () => {
  it("builds a unified diff for Edit with relative path", () => {
    const preview = buildEditApprovalPreview("Edit", {
      file_path: "/work/.tamma/worktrees/r1/wf-1/src/pagination.js",
      old_string: "function pageCount(total, perPage) {\n  return Math.floor(total / perPage);\n}",
      new_string: "function pageCount(total, perPage) {\n  return Math.ceil(total / perPage);\n}",
    });
    expect(preview).not.toBeNull();
    expect(preview?.summaryPath).toBe("src/pagination.js");
    expect(preview?.totalAdditions).toBe(1);
    expect(preview?.totalDeletions).toBe(1);
    expect(preview?.files[0]?.lines.some((l) => l.kind === "del" && l.text.includes("Math.floor"))).toBe(true);
    expect(preview?.files[0]?.lines.some((l) => l.kind === "add" && l.text.includes("Math.ceil"))).toBe(true);
  });

  it("builds hunks for MultiEdit", () => {
    const preview = buildEditApprovalPreview("MultiEdit", {
      file_path: "/work/.tamma/worktrees/r1/wf-1/src/pagination.js",
      edits: [
        { old_string: "const a = 1;", new_string: "const a = 2;" },
        { old_string: "const b = 3;", new_string: "const b = 4;" },
      ],
    });
    expect(preview?.summaryPath).toBe("src/pagination.js");
    expect(preview?.totalAdditions).toBe(2);
    expect(preview?.totalDeletions).toBe(2);
  });

  it("builds additions for Write", () => {
    const preview = buildEditApprovalPreview("Write", {
      file_path: "/work/.tamma/worktrees/r1/wf-1/test/page.test.js",
      content: "test('rounds up', () => {\n  expect(pageCount(25, 10)).toBe(3);\n});\n",
    });
    expect(preview?.summaryPath).toBe("test/page.test.js");
    expect(preview?.totalAdditions).toBe(3);
    expect(preview?.totalDeletions).toBe(0);
  });

  it("parses Codex and unified apply_patch shapes", () => {
    const codex = buildEditApprovalPreview("apply_patch", {
      patch: [
        "*** Begin Patch",
        "*** Update File: /work/.tamma/worktrees/r1/wf-1/src/pagination.js",
        "@@ -1,2 +1,2 @@",
        "-return Math.floor(total / perPage);",
        "+return Math.ceil(total / perPage);",
        "*** Add File: /work/.tamma/worktrees/r1/wf-1/test/new.test.js",
        "+assert.equal(pageCount(25, 10), 3);",
        "*** End Patch",
      ].join("\n"),
    });
    expect(codex?.files).toHaveLength(2);
    expect(codex?.files[0]?.path).toBe("src/pagination.js");
    expect(codex?.files[1]?.path).toBe("test/new.test.js");
    expect(codex?.summaryPath).toBe("src/pagination.js (+1 more)");

    const unified = buildEditApprovalPreview(
      "apply_patch",
      [
        "--- a/src/app.ts",
        "+++ b/src/app.ts",
        "@@ -1,1 +1,1 @@",
        "-oldLine()",
        "+newLine()",
      ].join("\n"),
    );
    expect(unified?.files[0]?.path).toBe("src/app.ts");
    expect(unified?.totalAdditions).toBe(1);
    expect(unified?.totalDeletions).toBe(1);
  });
});

describe("ApprovalCard edit preview UI", () => {
  it("shows relative path, unified diff, truncates with Show full, and hides raw JSON behind Details", async () => {
    const worktreePath = "/work/.tamma/worktrees/repo-99/wf-77/src/pagination.js";
    const addedLines = Array.from({ length: EDIT_PREVIEW_MAX_LINES + 8 }, (_, i) => `const line${i + 1} = ${i + 1};`).join("\n");
    const page = normalizeTurnPage({
      turn_id: "t-edit",
      status: "running",
      next_after_seq: 1,
      events: [],
      pending_approvals: [
        {
          request: {
            request_id: "req-edit",
            tool_name: "Write",
            input: {
              file_path: worktreePath,
              content: addedLines,
            },
          },
          expires_at_ms: 100_000,
        },
      ],
    });
    const approval = page.approvals[0]!;
    expect(approval.summary).toBe("src/pagination.js");
    expect(approval.summary).not.toContain("worktrees");

    render(ApprovalCard, { props: { approval, now: 10_000, projectName: "shop-utils" } });

    const previewEl = screen.getByTestId("approval-edit-preview");
    expect(screen.getByTestId("approval-edit-path")).toHaveTextContent("src/pagination.js");
    expect(previewEl.textContent).not.toContain("/work/.tamma");
    expect(previewEl.textContent).not.toContain("worktrees");

    // Truncated initially; line 1 is shown, last line is hidden until "Show full".
    const diffEl = screen.getByTestId("approval-edit-diff");
    expect(diffEl.textContent).toContain("const line1 = 1;");
    expect(diffEl.textContent).not.toContain(`const line${EDIT_PREVIEW_MAX_LINES + 8} =`);

    const toggle = screen.getByTestId("approval-show-full");
    expect(toggle).toHaveTextContent("Show full");
    await userEvent.click(toggle);
    expect(screen.getByTestId("approval-edit-diff").textContent).toContain(`const line${EDIT_PREVIEW_MAX_LINES + 8} =`);
    expect(toggle).toHaveTextContent("Show less");

    // Raw JSON is only inside the collapsed <details> disclosure.
    const details = screen.getByTestId("approval-raw-details") as HTMLDetailsElement;
    expect(details.open).toBe(false);
    expect(screen.getByTestId("approval-raw-json").textContent).toContain('"file_path"');
  });
});
