import { expect, it } from "vitest";
import type { StoredEvent } from "../ipc/types";
import { applyStoredEvents } from "./projection";
import { initialDaemonState } from "./reducer";

function event(seq: number, type: string, payload: Record<string, unknown>): StoredEvent {
  return {
    seq: String(seq), event_id: String(seq), type, schema_version: 1, correlation_id: "",
    recorded_at: "2026-12-18T12:00:00Z", payload: { projectId: "p", ...payload }, tags: [],
  };
}

it("names failed checks in automatic repair notices without rewriting a person's message or quoted text", () => {
  const state = initialDaemonState();
  const text = "Checks failed before merge: ask_completed, tests_on_head, future_check. Nothing was merged; Tamma is fixing them once by itself, then checks again.";
  applyStoredEvents(state, [
    event(1, "ORC.MESSAGE.APPENDED", { kind: "run.fixing", text }),
    event(2, "ORC.MESSAGE.SUBMITTED", { kind: "run.fixing", text }),
    event(3, "ORC.MESSAGE.APPENDED", { kind: "chat", text }),
    event(4, "ORC.MESSAGE.APPENDED", { kind: "run.fixing", text: text.replace(", tests_on_head, future_check", "") }),
  ], false, []);
  expect(state.threads["p"]).toMatchObject([
    { text: expect.stringContaining("Your requests · Tests on the branch · Another check") },
    { text }, { text },
    { text: "These checks failed before merging: Your requests. Nothing was merged. Tamma is trying one fix and will check again." },
  ]);
});

it("names overridden and skipped checks while retaining the identifiers used to determine completion", () => {
  const state = initialDaemonState();
  applyStoredEvents(state, [event(1, "WORKFLOW.COMPLETION.CHECKED", {
    workflow_id: "w", verdict: "all_done", overridden_checks: ["ask_completed"],
    summary: "Merged (accepted as is despite ask_completed; unverified skipped checks: exact_strings, branch_pushed) — Outside checks not run here: Slack",
  })], false, []);
  const item = state.completions["w"]!;
  expect(item.overriddenChecks).toEqual(["ask_completed"]);
  expect(item.summary).toContain("Your requests");
  expect(item.summary).toContain("Exact text tested · Branch pushed");
  expect(item.summary).toMatch(/ — Outside checks not run here: Slack$/);
  expect(item.summary).not.toContain("_");
});

it("labels failed checks in not-done completion summaries and leaves named requested work intact", () => {
  const state = initialDaemonState();
  const payload = { verdict: "not_finished", checks: [{ id: "ask_completed", ok: false }] };
  applyStoredEvents(state, [
    event(1, "WORKFLOW.COMPLETION.CHECKED", { ...payload, workflow_id: "a", summary: "Not done: ask_completed" }),
    event(2, "WORKFLOW.COMPLETION.CHECKED", { ...payload, workflow_id: "b", summary: "Not done: publish_changelog" }),
  ], false, []);
  expect(state.completions["a"]!.summary).toBe("Not done: Your requests");
  expect(state.completions["b"]!.summary).toBe("Not done: publish_changelog");
});
