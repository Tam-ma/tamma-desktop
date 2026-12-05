import { expect, it } from "vitest";
import { actionsFor, isTerminal, normalizeNode, normalizeTree, panels } from "./tree";

it("preserves the distinct provider and model fallbacks for unassigned siblings", () => {
  const { root } = normalizeTree({
    root: {
      thread_id: "parent",
      children: [
        {
          thread_id: "one",
          panel_id: "review",
          title: "Acceptance (first)",
          model_id: "one-model",
          status: "waiting",
        },
        { thread_id: "two", panel_id: "review", provider_instance_id: "two-provider", status: "completed" },
      ],
    },
  });
  expect(panels(root)).toEqual([
    {
      panelId: "review",
      title: "Acceptance",
      columns: [
        { threadId: "one", provider: "unassigned", model: "one-model", status: "waiting" },
        { threadId: "two", provider: "two-provider", model: "—", status: "completed" },
      ],
    },
  ]);
});

it.each([
  ["completed", true, true],
  ["merged", true, false],
  ["cancelled", true, false],
  ["failed", true, false],
  ["working", false, false],
  ["waiting", false, false],
] as const)(
  "uses the %s work state to determine which worktree actions remain available",
  (state, terminal, mergeBack) => {
    const node = normalizeNode({ thread_id: "child", work_state: state, workspace_mode: "worktree" })!;
    expect(isTerminal(node)).toBe(terminal);
    expect(actionsFor(node, false)).toEqual({ fork: !terminal, cancel: !terminal, mergeBack });
    expect(actionsFor(node, true)).toEqual({ fork: !terminal, cancel: false, mergeBack: false });
  },
);
