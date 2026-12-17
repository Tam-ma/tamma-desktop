import { expect, it } from "vitest";
import type { RunCompletionItem, SubThreadMeta, SubThreadStatus } from "../ipc/types";
import {
  dockStatusLabel,
  formatStatusLabel,
  isAskedItemCannotCheckHere,
  isCompletionAllDone,
  isCompletionDoneWithOutsideChecks,
  isLeadAllDone,
  notFinishedReason,
  plainDockErrorReason,
} from "./completion";

const finished: RunCompletionItem = { kind: "completion", id: "report", at: 1, projectId: "project", workflowId: "wf",
  checks: [], askedItems: [], summary: "", verdict: "all_done", nextStep: null };
const stage: SubThreadMeta = { id: "implement", workflowId: "wf", projectId: "project", workflowStage: true,
  title: "Implement", agent: "implementer", status: "done" };

it("infers the last top-level stage as lead only until an explicit lead is known", () => {
  const plan = { ...stage, id: "plan" };
  const child = { ...stage, id: "child", parentThreadId: "implement" };
  const unrelated = { ...stage, id: "other", workflowId: "elsewhere" };
  const threads = [plan, stage, child, unrelated];
  const results = { wf: finished };
  expect(threads.map(sub => isLeadAllDone(sub, threads, results))).toEqual([false, true, false, false]);
  const lead = { ...plan, isLead: true };
  expect([lead, stage].map(sub => isLeadAllDone(sub, [lead, stage], results))).toEqual([true, false]);
  expect(isLeadAllDone({ ...stage, isLead: false }, threads, results)).toBe(false);
});

it("chooses the first informative failure, missing work, or summary in that order", () => {
  const report: RunCompletionItem = { ...finished, verdict: "not_finished", checks: [
    { id: "passed", ok: true, reason: "Old check passed" }, { id: "silent", ok: false, reason: " " },
    { id: "tests", ok: false, reason: " Tests failed " }], askedItems: [{ text: "  Re-run audit ", done: false }],
    missingItems: ["Finish setup", "Verify build"], summary: " Audit unfinished " };
  expect(notFinishedReason(report)).toBe("Tests failed");
  report.checks.pop();
  expect(notFinishedReason(report)).toBe("Finish setup, Verify build");
  delete report.missingItems;
  expect(notFinishedReason(report)).toBe("Re-run audit");
  report.askedItems = [];
  expect(notFinishedReason(report)).toBe("Audit unfinished");
  report.summary = "";
  expect(notFinishedReason(report)).toBe("Old check passed");
  expect(notFinishedReason({ ...report, checks: [] })).toBe("Some items still need work.");
});

const dockLabels = { running: "Working", done: "Done", waiting: "Waiting on you", error: "Needs attention" } satisfies Record<SubThreadStatus, string>;
it.each(Object.entries(dockLabels))("renders %s in sentence case", (status, label) => {
  expect(dockStatusLabel(status as SubThreadStatus)).toBe(label);
});
it.each([
  [" Dry Run Completed ", "Preview done"], ["preview_completed", "Preview done"], ["STATE_RECORDED", "Progress recorded"],
  ["needs_you", "Needs your decision"], ["waiting_for_children", "Waiting on sub-workflows"],
  ["future_state", "Future state"], [" ", ""],
])("formats replay status %s", (raw, expected) => expect(formatStatusLabel(raw)).toBe(expected));

it("uses only the first nonblank line of a dock error", () => {
  expect(plainDockErrorReason("\r\n Try another model  \r\ninternal detail")).toBe("Try another model");
  expect(plainDockErrorReason("  ")).toBe(plainDockErrorReason(null));
});

it("rejects whitespace-only cannot_check_here reasons in shared UI eligibility checks", () => {
  const blankReasonItem = {
    text: "Verify in a real calendar app",
    done: false,
    cannotCheckHere: true,
    reason: "   \t\n ",
  };
  const validReasonItem = {
    text: "Verify in a real calendar app",
    done: false,
    cannotCheckHere: true,
    reason: "  Requires a real calendar app  ",
  };
  expect(isAskedItemCannotCheckHere(blankReasonItem)).toBe(false);
  expect(isAskedItemCannotCheckHere({ text: "Verify", done: false, cannotCheckHere: true })).toBe(false);
  expect(isAskedItemCannotCheckHere(validReasonItem)).toBe(true);

  const reportWithBlank: RunCompletionItem = {
    ...finished,
    askedItems: [blankReasonItem],
  };
  expect(isCompletionAllDone(reportWithBlank)).toBe(false);
  expect(notFinishedReason({ ...reportWithBlank, verdict: "not_finished" })).toBe("Verify in a real calendar app");

  const reportWithValid: RunCompletionItem = {
    ...finished,
    verdict: "done_with_outside_checks",
    askedItems: [validReasonItem],
  };
  expect(isCompletionAllDone(reportWithValid)).toBe(false);
  expect(isCompletionDoneWithOutsideChecks(reportWithValid)).toBe(true);

  // Legacy `all_done` events that contain outside checks are treated as finished with outside
  // checks rather than falling back to unfinished.
  const legacyAllDoneWithOutside: RunCompletionItem = {
    ...finished,
    verdict: "all_done",
    askedItems: [validReasonItem],
  };
  expect(isCompletionAllDone(legacyAllDoneWithOutside)).toBe(false);
  expect(isCompletionDoneWithOutsideChecks(legacyAllDoneWithOutside)).toBe(true);

  // Round 11 finding 3: when the user explicitly overrode `ask_completed` ("Accept as is"),
  // follow Rust's completed verdict even though the accepted missing item stays listed.
  const overriddenOutside: RunCompletionItem = {
    ...finished,
    verdict: "done_with_outside_checks",
    checks: [{ id: "ask_completed", ok: true, reason: "" }],
    askedItems: [{ text: "Fix the typo in preferences", done: false }, validReasonItem],
    missingItems: ["Fix the typo in preferences"],
    cannotCheckHere: [
      { text: "Verify in a real calendar app", reason: "Requires a real calendar app" },
    ],
    overriddenChecks: ["ask_completed"],
  };
  expect(isCompletionAllDone(overriddenOutside)).toBe(false);
  expect(isCompletionDoneWithOutsideChecks(overriddenOutside)).toBe(true);
  // Without an explicit `ask_completed` override, outstanding items still block completion.
  expect(isCompletionDoneWithOutsideChecks({ ...overriddenOutside, overriddenChecks: [] })).toBe(false);
  expect(
    isCompletionDoneWithOutsideChecks({ ...overriddenOutside, overriddenChecks: ["exact_strings"] }),
  ).toBe(false);

  // Same for `all_done` with `ask_completed` overridden and no outside checks.
  const overriddenAllDone: RunCompletionItem = {
    ...finished,
    verdict: "all_done",
    checks: [{ id: "ask_completed", ok: true, reason: "" }],
    askedItems: [{ text: "Fix the typo in preferences", done: false }],
    missingItems: ["Fix the typo in preferences"],
    overriddenChecks: ["ask_completed"],
  };
  expect(isCompletionAllDone(overriddenAllDone)).toBe(true);
  expect(isCompletionAllDone({ ...overriddenAllDone, overriddenChecks: [] })).toBe(false);
});

it("says a step stopped for a weaker model in the person's language, not the hub's words", () => {
  const failure = { code: "weaker_model_only", message: "Only a much weaker model is left in chain `c`.", details: null };
  expect(plainDockErrorReason({ failure })).toBe("Stopped: only a much weaker model is left");
  expect(plainDockErrorReason({ failure: { ...failure, code: "unavailable" } })).toBe("Only a much weaker model is left in chain `c`.");
  expect(plainDockErrorReason({ failure: { ...failure, code: "context_too_small" } })).toBe("Stopped: the prompt is too long for every available model");
});
