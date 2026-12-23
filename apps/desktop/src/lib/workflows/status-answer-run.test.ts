import { describe, expect, it } from "vitest";
import type { StoredEvent } from "../ipc/types";
import { overviewStatusFingerprint } from "../overview/model";
import { projectStoredEvent } from "../stores/projection";
import { type Effect, initialDaemonState } from "../stores/reducer";
import { isStatusAnswerRun } from "./status-answer-run";

/** Desktop's state after each run's `WORKFLOW.RUN.STARTED`, as tammad records it. */
function started(runs: Record<string, unknown>[]) {
  const state = initialDaemonState();
  const effects: Effect[] = [];
  runs.forEach((payload, i) => {
    const event: StoredEvent = {
      seq: String(i + 1), event_id: String(i + 1), recorded_at: "2026-12-23T10:00:00Z",
      schema_version: 1, correlation_id: `c${i}`, type: "WORKFLOW.RUN.STARTED",
      tags: [{ key: "projectId", value: "p1" }],
      payload: { status: "running", project_id: "p1", ...payload },
    };
    projectStoredEvent(state, event, effects);
  });
  return state;
}

describe("a status check is known by its run's own mark", () => {
  it("follows the run's status_check mark, whatever its flow is called", () => {
    const state = started([
      { workflow_id: "wf-renamed-check", definition_id: "status.report", status_check: true },
      { workflow_id: "wf-not-a-check", definition_id: "status-answer", status_check: false },
    ]);
    expect(state.workflowRuns["wf-renamed-check"]?.statusCheck).toBe(true);
    expect(isStatusAnswerRun(state.workflowRuns["wf-renamed-check"]!)).toBe(true);
    expect(isStatusAnswerRun(state.workflowRuns["wf-not-a-check"]!)).toBe(false);
  });

  it("knows a run started before runs carried the mark by its flow id", () => {
    const state = started([
      { workflow_id: "wf-old-check", definition_id: "status-answer" },
      { workflow_id: "wf-old-work", definition_id: "adl.issue-to-pr" },
    ]);
    expect(state.workflowRuns["wf-old-check"]?.statusCheck).toBeUndefined();
    expect(isStatusAnswerRun(state.workflowRuns["wf-old-check"]!)).toBe(true);
    expect(isStatusAnswerRun(state.workflowRuns["wf-old-work"]!)).toBe(false);
  });

  it("leaves a marked check out of the Overview's fingerprint and keeps real work in", () => {
    const work = { workflow_id: "wf-work", definition_id: "adl.issue-to-pr", status_check: false };
    const before = overviewStatusFingerprint(started([work]), [], "p1");
    const check = { workflow_id: "wf-check", definition_id: "status.report", status_check: true };
    expect(overviewStatusFingerprint(started([work, check]), [], "p1")).toBe(before);
    const more = { workflow_id: "wf-more", definition_id: "adl.issue-to-pr", status_check: false };
    expect(overviewStatusFingerprint(started([work, more]), [], "p1")).not.toBe(before);
  });
});
