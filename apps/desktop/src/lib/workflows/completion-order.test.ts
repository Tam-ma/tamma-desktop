import { describe, expect, it } from "vitest";
import { demoSnapshot } from "../../test/fixtures/demo-data";
import type { RunCompletionItem, StoredEvent } from "../ipc/types";
import { applyStoredEvents } from "../stores/projection";
import { applyBatch, initialDaemonState } from "../stores/reducer";
import { completionAwaitsPerson, orderForPerson } from "./completion";

const WF = "wf-tabby";
const FAILED = {
  workflow_id: WF, project_id: "p", verdict: "not_finished", asked_items: [],
  checks: [{ id: "end_state", ok: false, reason: "Workflow failed before reaching its end." }],
  next_step: { label: "Continue", action: "continue" },
};
const MERGE = {
  workflow_id: WF, project_id: "p", verdict: "ready_to_merge", asked_items: [],
  checks: [{ id: "end_state", ok: true, reason: "" }],
  next_step: { label: "Merge this branch locally", action: "merge_branch" },
  ready_to_merge: { branch: "tamma/tabby", command: "git merge tamma/tabby", message: "Your checkout has changes." },
};
const ALL_DONE = { workflow_id: WF, project_id: "p", verdict: "all_done", asked_items: [],
  checks: [{ id: "end_state", ok: true, reason: "" }], summary: "Done" };

function timeline(state = initialDaemonState()) {
  let sequence = 0;
  function append(type: string, payload: Record<string, unknown>) {
    const seq = String(++sequence);
    const event: StoredEvent = { type, seq, payload, tags: [], event_id: "event-" + seq,
      schema_version: 1, correlation_id: "c", recorded_at: `2026-12-06T00:27:${String(sequence).padStart(2, "0")}Z` };
    applyStoredEvents(state, [event], false, []);
  }
  const orc = (text: string) => append("ORC.MESSAGE.APPENDED", { author: "orc", projectId: "p", text });
  const failed = () => append("WORKFLOW.COMPLETION.CHECKED", FAILED);
  return { state, append, orc, failed };
}

const ids = (items: readonly { id: string }[]) => items.map((item) => item.id);
const card = (items: readonly { id: string }[] = []) =>
  items.find((item) => item.id === `completion-${WF}`) as RunCompletionItem | undefined;

describe("a workflow card that needs the person", () => {
  // The v0.1.43 tabby-currency run: the run failed, then Tamma wrote three messages about it.
  it("stays the newest item while Tamma keeps writing after the failure", () => {
    const { state, append, orc, failed } = timeline();
    append("WORKFLOW.RUN.STARTED", { workflow_id: WF, project_id: "p" });
    orc("The work has started.");
    failed();
    append("WORKFLOW.RUN.FAILED", { workflow_id: WF, project_id: "p", message: "Model is unavailable." });
    orc("The run stopped while planning.");
    orc("I'm moving the run onto that account.");
    orc("I reached the limit for actions in this reply.");

    const shown = orderForPerson(state.threads["p"]!, []);
    expect(shown.at(-1)).toMatchObject({ kind: "completion", workflowId: WF });
    expect(shown).toHaveLength(state.threads["p"]!.length);
  });

  it("stays after a reply that is still streaming", () => {
    const { state, orc, failed } = timeline();
    failed();
    orc("Checking where the run stands.");
    const streaming = [{ kind: "message" as const, role: "orc" as const, id: "live", text: "Looking…",
      author: "Tamma", at: 0, streaming: true }];
    expect(ids(orderForPerson(state.threads["p"]!, streaming)).slice(-2)).toEqual(["live", `completion-${WF}`]);
  });

  it.each(["WORKFLOW.RUN.RESUMED", "WORKFLOW.RUN.STARTED", "WORKFLOW.RUN.COMPLETED", "WORKFLOW.RUN.CANCELLED",
    "WORKFLOW.RUN.REJECTED"])("goes back to where it arrived and stops waiting after %s", (type) => {
    const { state, append, orc, failed } = timeline();
    failed();
    orc("The run stopped while planning.");
    append(type, { workflow_id: WF, project_id: "p" });
    orc("Later message.");

    expect(ids(orderForPerson(state.threads["p"]!, []))).toEqual(ids(state.threads["p"]!));
    expect(orderForPerson(state.threads["p"]!, []).at(-1)).toMatchObject({ text: "Later message." });
    expect(completionAwaitsPerson(card(state.threads["p"])!)).toBe(false);
    expect(completionAwaitsPerson(state.completions[WF]!)).toBe(false);
  });

  it("stops waiting even when it is filed under another project than the run's", () => {
    const { state, append, orc, failed } = timeline();
    append("WORKFLOW.RUN.STARTED", { workflow_id: WF, project_id: "q" });
    failed();
    orc("The run stopped.");
    expect(card(state.threads["p"])).toBeDefined();
    expect(state.workflowRuns[WF]?.projectId).toBe("q");

    append("WORKFLOW.RUN.CANCELLED", { workflow_id: WF });
    expect(completionAwaitsPerson(card(state.threads["p"])!)).toBe(false);
    expect(orderForPerson(state.threads["p"]!, []).at(-1)).toMatchObject({ text: "The run stopped." });
  });

  it("stops waiting when it was loaded from a snapshot that keeps separate copies", () => {
    const failedCard: RunCompletionItem = { kind: "completion", id: `completion-${WF}`, workflowId: WF,
      projectId: "p", verdict: "not_finished", checks: [{ id: "end_state", ok: false, reason: "Failed." }],
      askedItems: [], summary: "", nextStep: { label: "Continue", action: "continue" }, at: 1 };
    const snapshot = demoSnapshot(1_800_000_000_000);
    snapshot.threads = { p: [structuredClone(failedCard)] };
    snapshot.completions = { [WF]: structuredClone(failedCard) };
    const state = initialDaemonState();
    applyBatch(state, [{ kind: "snapshot", snapshot }]);
    const { append, orc } = timeline(state);
    orc("Snapshot reply.");
    expect(orderForPerson(state.threads["p"]!, []).at(-1)).toMatchObject({ id: `completion-${WF}` });

    append("WORKFLOW.RUN.RESUMED", { workflow_id: WF, project_id: "p" });
    expect(completionAwaitsPerson(card(state.threads["p"])!)).toBe(false);
    expect(completionAwaitsPerson(state.completions[WF]!)).toBe(false);
    expect(orderForPerson(state.threads["p"]!, []).at(-1)).toMatchObject({ text: "Snapshot reply." });
  });

  it("lands at the end of the thread when the same workflow is checked again", () => {
    const { state, append, orc, failed } = timeline();
    failed();
    append("WORKFLOW.RUN.RESUMED", { workflow_id: WF, project_id: "p" });
    orc("It is running again.");
    failed();

    expect(state.threads["p"]!.at(-1)).toMatchObject({ kind: "completion", workflowId: WF });
    expect(state.threads["p"]!.filter((item) => item.kind === "completion")).toHaveLength(1);
    expect(completionAwaitsPerson(card(state.threads["p"])!)).toBe(true);
    expect(orderForPerson(state.threads["p"]!, []).at(-1)).toMatchObject({ kind: "completion", workflowId: WF });
  });

  it.each([["all_done", ALL_DONE], ["ready_to_merge", MERGE]] as const)(
    "a re-check that comes back %s is news at the end, then stays where it arrived",
    (_verdict, payload) => {
      const { state, append, orc, failed } = timeline();
      failed();
      append("WORKFLOW.RUN.RESUMED", { workflow_id: WF, project_id: "p" });
      orc("It is running again.");
      append("WORKFLOW.COMPLETION.CHECKED", payload);
      expect(state.threads["p"]!.at(-1)).toMatchObject({ kind: "completion", workflowId: WF });
      expect(state.threads["p"]!.filter((item) => item.kind === "completion")).toHaveLength(1);

      orc("Anything else?");
      expect(completionAwaitsPerson(card(state.threads["p"])!)).toBe(false);
      expect(ids(orderForPerson(state.threads["p"]!, []))).toEqual(ids(state.threads["p"]!));
      expect(orderForPerson(state.threads["p"]!, []).at(-1)).toMatchObject({ text: "Anything else?" });
    },
  );

  it("counts an unfinished check without merge details as waiting, but not work ready to merge", () => {
    const { state, append } = timeline();
    append("WORKFLOW.COMPLETION.CHECKED", { ...MERGE, ready_to_merge: undefined });
    expect(completionAwaitsPerson(state.completions[WF]!)).toBe(true);
    append("WORKFLOW.COMPLETION.CHECKED", MERGE);
    expect(completionAwaitsPerson(state.completions[WF]!)).toBe(false);
  });
});
