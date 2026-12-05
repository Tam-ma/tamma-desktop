import { expect, it } from "vitest";
import type { RunCompletionItem, SubThreadMeta } from "../ipc/types";
import { isCompletionAllDone, isLeadSubThread, localizedNextStepLabel } from "./completion";

it("requires every requested item and check to pass before displaying the completion stamp", () => {
  const report: RunCompletionItem = {
    kind: "completion",
    id: "check",
    at: 1,
    projectId: "repo",
    workflowId: "wf",
    checks: [{ id: "tests", ok: true, reason: "" }],
    askedItems: [{ text: "Documentation", done: true }],
    summary: "",
    verdict: "all_done",
    nextStep: null,
  };
  expect(isCompletionAllDone(report)).toBe(true);
  expect(isCompletionAllDone({ ...report, checks: [{ id: "tests", ok: false, reason: "" }] })).toBe(false);
  expect(isCompletionAllDone({ ...report, askedItems: [{ text: "Documentation", done: false }] })).toBe(false);
  expect(isCompletionAllDone({ ...report, missingItems: ["Guide"] })).toBe(false);
});

it("recognizes the legacy lead names and requires a matching top-level workflow stage", () => {
  const sub: SubThreadMeta = {
    id: "current",
    projectId: "repo",
    workflowId: "flow",
    agent: "builder",
    title: "Build",
    workflowStage: true,
    status: "running",
  };
  for (const agent of [" Lead ", "ORC", "Tamma", "Tamma AI"])
    expect(isLeadSubThread({ ...sub, agent })).toBe(true);
  expect(isLeadSubThread(sub)).toBe(false);
  expect(
    isLeadSubThread(sub, [
      { ...sub, workflowId: "other" },
      { ...sub, parentThreadId: "p" },
    ]),
  ).toBe(false);
  expect(isLeadSubThread({ ...sub, workflowStage: false }, [sub])).toBe(false);
});
it.each([
  ["0 feedback items", "Address review"],
  ["review", "Address review"],
  ["1 item", "Address 1 review comment"],
  ["12 items", "Address 12 review comments"],
])("labels review action %s", (label, expected) =>
  expect(localizedNextStepLabel({ action: "address_review", label })).toBe(expected),
);
it("shows the daemon's supplied label for an action from a newer protocol", () => {
  const step = JSON.parse('{"action":"confirm_delivery","label":"Confirm delivery"}');
  expect(localizedNextStepLabel(step)).toBe("Confirm delivery");
});
