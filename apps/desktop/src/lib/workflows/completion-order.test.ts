import { describe, expect, it } from "vitest";
import type { StoredEvent } from "../ipc/types";
import { applyStoredEvents } from "../stores/projection";
import { initialDaemonState } from "../stores/reducer";
import { orderForPerson } from "./completion";

const WF = "wf-tabby";

function timeline() {
  const state = initialDaemonState();
  let sequence = 0;
  function append(type: string, payload: Record<string, unknown>) {
    const seq = String(++sequence);
    const event: StoredEvent = { type, seq, payload, tags: [], event_id: "event-" + seq,
      schema_version: 1, correlation_id: "c", recorded_at: `2026-12-06T00:27:${String(sequence).padStart(2, "0")}Z` };
    applyStoredEvents(state, [event], false, []);
  }
  const orc = (text: string) => append("ORC.MESSAGE.APPENDED", { author: "orc", projectId: "p", text });
  const failed = () => append("WORKFLOW.COMPLETION.CHECKED", {
    workflow_id: WF, project_id: "p", verdict: "not_finished", asked_items: [],
    checks: [{ id: "end_state", ok: false, reason: "Workflow failed before reaching its end." }],
    next_step: { label: "Continue", action: "continue" },
  });
  return { state, append, orc, failed };
}

const ids = (items: readonly { id: string }[]) => items.map((item) => item.id);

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

  it("goes back to its place once the workflow runs again", () => {
    const { state, append, orc, failed } = timeline();
    failed();
    orc("The run stopped while planning.");
    append("WORKFLOW.RUN.RESUMED", { workflow_id: WF, project_id: "p" });
    orc("It is running again.");

    expect(ids(orderForPerson(state.threads["p"]!, []))).toEqual(ids(state.threads["p"]!));
    expect(orderForPerson(state.threads["p"]!, []).at(-1)).toMatchObject({ text: "It is running again." });
  });

  it("lands at the end of the thread when the same workflow is checked again", () => {
    const { state, append, orc, failed } = timeline();
    failed();
    append("WORKFLOW.RUN.RESUMED", { workflow_id: WF, project_id: "p" });
    orc("It is running again.");
    failed();

    expect(state.threads["p"]!.at(-1)).toMatchObject({ kind: "completion", workflowId: WF });
    expect(state.threads["p"]!.filter((item) => item.kind === "completion")).toHaveLength(1);
    expect(orderForPerson(state.threads["p"]!, []).at(-1)).toMatchObject({ kind: "completion", workflowId: WF });
  });

  it("keeps a finished workflow's card where it arrived", () => {
    const { state, append, orc } = timeline();
    append("WORKFLOW.COMPLETION.CHECKED", { workflow_id: WF, project_id: "p", verdict: "all_done",
      asked_items: [], checks: [{ id: "end_state", ok: true, reason: "" }], summary: "Done" });
    orc("Anything else?");
    expect(ids(orderForPerson(state.threads["p"]!, []))).toEqual(ids(state.threads["p"]!));
  });
});
