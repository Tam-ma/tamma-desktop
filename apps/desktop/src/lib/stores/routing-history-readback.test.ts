import { expect, it } from "vitest";
import type { StoredEvent } from "../ipc/types";
import { projectStoredEvent } from "./projection";
import { initialDaemonState, MAX_DECISION_EVALUATIONS, MAX_USAGE_RECORDS } from "./reducer";

function history() {
  const state = initialDaemonState();
  let next = 0;
  function append(type: string, payload: Record<string, unknown>, correlation = "", id?: string) {
    const seq = String(++next);
    const event: StoredEvent = { type, payload, correlation_id: correlation, event_id: id ?? seq, seq,
      schema_version: 1, recorded_at: "2026-01-01T00:00:00Z", tags: [] };
    projectStoredEvent(state, event, []);
  }
  return { state, append };
}

it("joins partial selection outcomes to the latest P3 evaluation for that operation", () => {
  const { state, append } = history();
  append("DECISION.EVALUATE.COMPLETED", { point_id: "P3", operation_id: "docs" });
  append("DECISION.EVALUATE.COMPLETED", { point_id: "P3", operation_id: "docs" });
  append("DECISION.EVALUATE.COMPLETED", { point_id: "P1", operation_id: "docs" });
  append("PROVIDER_FAILOVER.SELECT.SUCCEEDED", { selected_model: "small" }, "docs");
  append("PROVIDER_FAILOVER.SELECT.SUCCEEDED", { operation_id: "docs", why_this_model: "Within budget" });
  append("PROVIDER_FAILOVER.SELECT.SUCCEEDED", { operation_id: "docs" });
  append("PROVIDER_FAILOVER.SELECT.SUCCEEDED", { model: "unrelated" });
  expect(state.decisionEvaluations.map(row => row.outcome)).toEqual([undefined, { selectedModel: "small", whyThisModel: "Within budget" }, undefined]);
});

it("keeps only valid answer measurements and deduplicates a redelivered evaluation", () => {
  const { state, append } = history();
  const payload = { point_id: "P3", answers: { level: { type: "noul" }, confidence: { type: "score", score: 2 },
    rank: { type: "score", confidence: 1 }, choice: { type: "choice", choice: "quick" },
    yes: { type: "choice", choice: "go", confidence: 0.8 } } };
  append("DECISION.EVALUATE.COMPLETED", payload, "docs", "evaluation");
  append("DECISION.EVALUATE.COMPLETED", { ...payload, answers: {} }, "docs", "evaluation");
  expect(state.decisionEvaluations).toMatchObject([{ id: "evaluation", answers: { yes: { type: "choice", choice: "go", confidence: 0.8, probabilities: {} } } }]);
  expect(Object.keys(state.decisionEvaluations[0]!.answers)).toEqual(["yes"]);
});

it("drops the oldest evaluation once the history reaches its retention limit", () => {
  const { state, append } = history();
  for (let i = 0; i <= MAX_DECISION_EVALUATIONS; i++) append("DECISION.EVALUATE.COMPLETED", { point_id: "P3" });
  expect(state.decisionEvaluations).toHaveLength(MAX_DECISION_EVALUATIONS);
  expect(state.decisionEvaluations[0]?.id).toBe("2");
  expect(state.decisionEvaluations.at(-1)?.id).toBe(String(MAX_DECISION_EVALUATIONS + 1));
});

it("retains the latest usage on a full history even when a turn only reported its total cost", () => {
  const { state, append } = history();
  const event = { accountId: "docs", model: "small", usage: { cost_usd: 0.25 } };
  append("PROVIDER_RUN.FINISH.SUCCEEDED", event);
  const first = state.usage[0]!;
  state.usage = Array.from({ length: MAX_USAGE_RECORDS }, (_, index) => ({ ...first, id: "old-" + index }));
  append("PROVIDER_RUN.FINISH.SUCCEEDED", event);
  expect(state.usage).toHaveLength(MAX_USAGE_RECORDS);
  expect(state.usage[0]?.id).toBe("old-1");
  expect(state.usage.at(-1)).toMatchObject({ model: "unknown", input: 0, output: 0, reportedUsd: 0.25 });
});
