import { cleanup, render } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it } from "vitest";
import OrcRow from "../components/canvas/OrcRow.svelte";
import DecisionCard from "../components/lawh/DecisionCard.svelte";
import { i18n } from "../i18n/i18n.svelte";

import type { StoredEvent } from "../ipc/types";
import { applyStoredEvents } from "./projection";
import { initialDaemonState } from "./reducer";

afterEach(() => {
  cleanup();
  i18n.setLocale("en");
  i18n.setExperimental([]);
});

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
  const rows = state.threads["p"]!.map((item) => render(OrcRow, { item }).container);
  expect(rows[0]).toHaveTextContent("Your requests · Tests on the branch · Another check");
  expect(rows[1]).toHaveTextContent(text);
  expect(rows[2]).toHaveTextContent(text);
  expect(rows[3]).toHaveTextContent("These checks failed before merging: Your requests. Nothing was merged. Tamma is trying one fix and will check again.");
});

it("names overridden and skipped checks while retaining the identifiers used to determine completion", () => {
  const state = initialDaemonState();
  applyStoredEvents(state, [event(1, "WORKFLOW.COMPLETION.CHECKED", {
    workflow_id: "w", verdict: "all_done", overridden_checks: ["ask_completed"],
    summary: "Merged (accepted as is despite ask_completed; unverified skipped checks: exact_strings, branch_pushed) — Outside checks not run here: Slack",
  })], false, []);
  const item = state.completions["w"]!;
  expect(item.overriddenChecks).toEqual(["ask_completed"]);
  const summary = render(OrcRow, { item }).container.textContent!;
  expect(summary).toContain("Your requests");
  expect(summary).toContain("Exact text tested · Branch pushed");
  expect(summary).toContain(" — Outside checks not run here: Slack");
  expect(summary).not.toContain("_");
});

it("labels failed checks in not-done completion summaries and leaves named requested work intact", () => {
  const state = initialDaemonState();
  const payload = { verdict: "not_finished", checks: [{ id: "ask_completed", ok: false }] };
  applyStoredEvents(state, [
    event(1, "WORKFLOW.COMPLETION.CHECKED", { ...payload, workflow_id: "a", summary: "Not done: ask_completed" }),
    event(2, "WORKFLOW.COMPLETION.CHECKED", { ...payload, workflow_id: "b", summary: "Not done: publish_changelog" }),
  ], false, []);
  expect(render(OrcRow, { item: state.completions["a"]! }).container).toHaveTextContent("Not done: Your requests");
  expect(render(OrcRow, { item: state.completions["b"]! }).container).toHaveTextContent("Not done: publish_changelog");
});

it("updates the mounted repair notice and completion when the locale changes without replay", async () => {
  i18n.setExperimental(["arabic"]);
  const state = initialDaemonState();
  applyStoredEvents(state, [
    event(1, "ORC.MESSAGE.APPENDED", {
      kind: "run.fixing", text: "Checks failed before merge: ask_completed. Nothing was merged; Tamma is fixing them once by itself, then checks again.",
    }),
    event(2, "WORKFLOW.COMPLETION.CHECKED", {
      workflow_id: "w", verdict: "not_finished", checks: [{ id: "ask_completed", ok: false }],
      summary: "Not done: ask_completed",
    }),
    event(3, "WORKFLOW.COMPLETION.CHECKED", {
      workflow_id: "accepted", verdict: "all_done", overridden_checks: ["ask_completed"],
      summary: "Merged (accepted as is despite ask_completed; unverified skipped checks: exact_strings)",
    }),
  ], false, []);
  const rows = state.threads["p"]!.map((item) => render(OrcRow, { item }).container);
  expect(rows).toHaveLength(3);
  for (const row of rows) expect(row).toHaveTextContent("Your requests");
  i18n.setLocale("ar");
  await tick();
  expect(rows[2]).toHaveTextContent("اختبار النص الحرفي");
  for (const row of rows) {
    expect(row).toHaveTextContent("طلباتك");
    expect(row).not.toHaveTextContent("Your requests");
  }
  i18n.setLocale("en");
  await tick();
  for (const row of rows) expect(row).toHaveTextContent("Your requests");
});

it("uses the failed check list when the missing request itself looks like an identifier", () => {
  const state = initialDaemonState();
  applyStoredEvents(state, [event(1, "LAWH.DECISION.PUBLISHED", {
    decisionId: "task-d", source: "task", taskKind: "escalation", severity: "always_escalate",
    title: "Not done: publish_changelog",
    subject: { kind: "not_done", failed_checks: ["ask_completed"], open: { ask_completed: ["publish_changelog"] } },
    summary: "Not done: publish_changelog. Fix the failing checks and check again, or stop the run.\nask_completed: Still missing.",
  })], false, []);
  const { container } = render(DecisionCard, { decision: state.decisions[0]!, compact: true });
  expect(container).not.toHaveTextContent("ask_completed");
  expect(container).toHaveTextContent("Your requests: Still missing.");
  expect(container).toHaveTextContent("Not done: publish_changelog");
  expect(container).not.toHaveTextContent("Another check");
});

it("preserves ordinary approval prose even if a repeated identifier looks like a check name", () => {
  const state = initialDaemonState();
  const summary = "Not done: publish_changelog.\npublish_changelog: a command you need to run.";
  applyStoredEvents(state, [event(1, "LAWH.DECISION.PUBLISHED", {
    decisionId: "task-d", source: "task", taskKind: "approval", severity: "always_escalate",
    title: "Review release", subject: { kind: "review" }, summary,
  })], false, []);
  const { container } = render(DecisionCard, { decision: state.decisions[0]!, compact: true });
  expect(container).toHaveTextContent("publish_changelog: a command you need to run.");
  expect(state.decisions[0]?.summary).toBe(summary);
  expect(container).not.toHaveTextContent("Another check");
});

it("names an unknown failure in the heading and the matching generated reason", () => {
  const state = initialDaemonState();
  applyStoredEvents(state, [event(1, "LAWH.DECISION.PUBLISHED", {
    decisionId: "task-d", source: "task", taskKind: "escalation", severity: "always_escalate",
    title: "Not done: future_check", subject: { kind: "not_done", failed_checks: ["future_check"] },
    summary: "Not done: future_check. Fix the failing checks and check again, or stop the run.\nfuture_check: No evidence.",
  })], false, []);
  const { container } = render(DecisionCard, { decision: state.decisions[0]!, compact: true });
  expect(container).not.toHaveTextContent("future_check");
  expect(container).toHaveTextContent("Another check: No evidence.");
});

it("labels a not-done heading when its failed checks are unknown or empty, but keeps a request named like a check", async () => {
  const { plainNotDoneTitle } = await import("../workflows/not-done");
  expect(plainNotDoneTitle("Not done: ask_completed")).toContain("Your requests");
  expect(plainNotDoneTitle("Not done: ask_completed", [])).toContain("Your requests");
  expect(plainNotDoneTitle("Not done: publish_changelog", ["ask_completed"])).toBe("Not done: publish_changelog");
});
