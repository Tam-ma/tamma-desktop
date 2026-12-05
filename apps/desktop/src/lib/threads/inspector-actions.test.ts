import { expect, it } from "vitest";
import { actionsFor, flatten, normalizeTree, panels, rootsOf } from "./tree";

it.each(["completed", "cancelled", "failed", "merged", "running", "idle"])(
  "gates root and child controls for %s trees", work_state => {
    const terminal = ["completed", "cancelled", "failed", "merged"].includes(work_state);
    for (const workspace_mode of ["shared", "worktree"]) {
      const { root } = normalizeTree({ root: { thread_id: "parent", work_state, workspace_mode,
        children: [null, { id: "missing-wire-key" }, { thread_id: "child", work_state, workspace_mode }] } });
      const nodes = flatten(root);
      expect(nodes.map(({ node, depth, hasChildren }) => [node.id, depth, hasChildren]))
        .toEqual([["parent", 0, true], ["child", 1, false]]);
      expect(actionsFor(nodes[0]!.node, true)).toEqual({ fork: !terminal, mergeBack: false, cancel: false });
      expect(actionsFor(nodes[1]!.node, false)).toEqual({ fork: !terminal,
        mergeBack: workspace_mode === "worktree" && work_state === "completed", cancel: !terminal });
    }
  },
);

it.each([null, {}, { root: { title: "No id" }, threads: "broken" }])("keeps malformed trees empty", raw => {
  const { root } = normalizeTree(raw);
  expect(flatten(root)).toEqual([]);
  expect(panels(root)).toEqual([]);
  expect(rootsOf(raw)).toEqual([]);
});
