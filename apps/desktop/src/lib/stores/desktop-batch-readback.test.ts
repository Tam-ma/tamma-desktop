import { expect, it } from "vitest";
import { demoSnapshot } from "../../test/fixtures/demo-data";
import { DEFAULT_CONFIG } from "../config/studio";
import { DaemonStore } from "./daemon.svelte";
import { applyBatch } from "./reducer";

it("moves a finished subthread to history while retaining the scrollback from before its rename", () => {
  const store = new DaemonStore();
  store.state.activeProjectId = "work";
  const subThread = { id: "qa", projectId: "work", agent: "tester", title: "Checks", status: "running" } as const;
  applyBatch(store.state, [{ kind: "subthread.upsert", subThread },
    { kind: "subthread.line", subThreadId: "qa", line: { id: "line", at: 1, who: "agent", text: "Verified" } }]);
  expect(store.activeSubThreads[0]?.lines[0]?.text).toBe("Verified");
  applyBatch(store.state, [{ kind: "subthread.upsert", subThread: { ...subThread, status: "done", title: "Completed checks" } }]);
  expect(store.activeSubThreads).toHaveLength(0);
  expect(store.doneSubThreads).toMatchObject([{ title: "Completed checks", lines: [{ text: "Verified" }] }]);
});

it("counts only pending proposals for the navigation badge as proposals resolve", () => {
  const store = new DaemonStore();
  const proposal = { id: "p", prompt: "", summary: "Adjust autonomy", config: DEFAULT_CONFIG, at: 1,
    changes: [], notUnderstood: [], status: "pending" } as const;
  const pending = { ...proposal, changes: [], notUnderstood: [] };
  applyBatch(store.state, [{ kind: "config.proposal", proposal: pending },
    { kind: "config.proposal", proposal: { ...pending, id: "other" } }]);
  expect(store.pendingProposals.map(p => p.id)).toEqual(["p", "other"]);
  applyBatch(store.state, [{ kind: "config.proposal", proposal: { ...pending, status: "applied" } }]);
  expect(store.pendingProposals.map(p => p.id)).toEqual(["other"]);
});

it("keeps the latest turn diff in the right pane independently for each selected project", () => {
  const store = new DaemonStore();
  const template = demoSnapshot(2000).diffs[0]!;
  for (const [projectId, id, at] of [["one", "initial", 2], ["two", "unrelated", 10],
    ["one", "latest", 5], ["one", "delayed", 3]] as const) {
    applyBatch(store.state, [{ kind: "diff", diff: { ...template, projectId, id, at } }]);
  }
  store.state.activeProjectId = "one";
  expect(store.activeDiff?.id).toBe("latest");
  store.state.activeProjectId = "two";
  expect(store.activeDiff?.id).toBe("unrelated");
});
