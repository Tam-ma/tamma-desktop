import { describe, expect, it } from "vitest";
import type { LawhDecision } from "../ipc/types";
import { paneDecisions } from "./pane-decisions";

function card(id: string, over: Partial<LawhDecision> = {}): LawhDecision {
  return {
    id,
    projectId: "tabby",
    title: id,
    summary: "",
    url: "",
    status: "pending",
    at: 1,
    severity: "normal",
    options: [{ id: "accept", label: "Confirm and re-check", votes: 0 }],
    myVote: null,
    lockedOption: null,
    source: "task",
    ...over,
  } as LawhDecision;
}

describe("right pane decisions", () => {
  it("closes a Not done card once the person answers it (TAM-88)", () => {
    const open = card("task-nd", { notDone: true, severity: "always_escalate" });
    expect(paneDecisions([open], "tabby", null).map((d) => d.id)).toEqual(["task-nd"]);
    const answered = { ...open, status: "decided" as const, lockedOption: "accept" };
    expect(paneDecisions([answered], "tabby", null)).toEqual([]);
    // Asked for by name, it still shows.
    expect(paneDecisions([answered], "tabby", "task-nd").map((d) => d.id)).toEqual(["task-nd"]);
  });

  it("closes an answered clarification once the run goes on (v0.1.51 gridcalc-sort)", () => {
    const open = card("task-open-points", {
      title: "Open points in the requirements",
      summary: "Answer them to start planning",
      taskKind: "clarification",
      severity: "always_escalate",
    });
    expect(paneDecisions([open], "tabby", null).map((d) => d.id)).toEqual(["task-open-points"]);
    const answered = { ...open, status: "decided" as const, lockedOption: "accept" };
    expect(paneDecisions([answered], "tabby", null)).toEqual([]);
    // Asked for by name, it still shows.
    expect(paneDecisions([answered], "tabby", "task-open-points").map((d) => d.id)).toEqual(["task-open-points"]);
  });

  it("keeps other answered cards of the active project, after the open ones", () => {
    const decided = card("plan", { status: "decided", lockedOption: "accept", at: 5 });
    const other = card("elsewhere", { projectId: "gridcalc", status: "decided", at: 6 });
    const open = card("question", { at: 2 });
    expect(paneDecisions([decided, other, open], "tabby", null).map((d) => d.id)).toEqual(["question", "plan"]);
  });
});
