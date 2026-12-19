import { describe, expect, it } from "vitest";
import type { StoredEvent } from "../ipc/types";
import { applyStoredEvents } from "./projection";
import { initialDaemonState } from "./reducer";

function timeline() {
  const state = initialDaemonState();
  let sequence = 0;
  const append = (type: string, payload: Record<string, unknown>) => {
    const seq = String(++sequence);
    const event: StoredEvent = { type, seq, payload, tags: [], event_id: `event-${seq}`, schema_version: 1, correlation_id: "c",
      recorded_at: `2026-12-19T10:00:${String(sequence).padStart(2, "0")}Z` };
    applyStoredEvents(state, [event], false, []);
  };
  return { state, append };
}

describe("a status check (status-answer) in the project projection", () => {
  it("never makes the project look busy or names a current task", () => {
    const { state, append } = timeline();
    append("WORKFLOW.RUN.STARTED", { workflow_id: "wf-status", project_id: "p", definition_id: "status-answer", current_stage_id: "gather" });
    const project = state.projects.find((p) => p.id === "p")!;
    expect(state.workflowRuns["wf-status"]?.definitionId).toBe("status-answer");
    expect(project.status).toBe("idle");
    expect(project.currentTask).toBe("");
  });

  it("still counts the project's real work beside it", () => {
    const { state, append } = timeline();
    append("WORKFLOW.RUN.STARTED", { workflow_id: "wf-work", project_id: "p", definition_id: "adl.feature", current_stage_id: "plan" });
    append("WORKFLOW.RUN.STARTED", { workflow_id: "wf-status", project_id: "p", definition_id: "adl.status-answer", current_stage_id: "gather" });
    expect(state.projects.find((p) => p.id === "p")!.status).toBe("running");
  });
});
