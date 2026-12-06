import { expect, it, vi } from "vitest";
import { DaemonStore } from "./daemon.svelte";

it("reads the task revision before submitting an answer to a card that has not arrived yet", async () => {
  const store = new DaemonStore();
  const task = { task_id: "task-review", project_id: "docs", state: "pending", kind: "acceptance", revision: 7 };
  vi.spyOn(store, "request").mockImplementation(async (_cmd, args) => {
    if (!("op" in args)) throw new Error("Unexpected host request");
    const op = args.op;
    if (op.op === "task_inbox") return { tasks: [task] };
    if (op.op === "task_respond" && op.task_id === task.task_id && op.expected_revision === task.revision && op.response === "accept") {
      return { task: { ...task, state: "resolved", revision: 8, response: { decision: "accept" } } };
    }
    throw new Error("Task revision changed");
  });
  const result = await store.answerDecision(task.task_id, "accept");
  expect(result).toMatchObject({ state: "committed", settled: true });
  expect(store.state.decisions).toMatchObject([{ id: task.task_id, status: "decided", taskRevision: 8, lockedOption: "accept" }]);
});

it("uses the revision and vote sequence from a fresh Reading Room read", async () => {
  const store = new DaemonStore();
  const decision = { decisionId: "review", revision: 4, answerSeq: 8, status: "open" };
  vi.spyOn(store, "request").mockImplementation(async (_cmd, args) => {
    if (!("op" in args)) throw new Error("Unexpected host request");
    const op = args.op;
    if (op.op === "lawh_decisions") return { decisions: [decision] };
    if (op.op === "lawh_decision_answer" && op.decision_id === decision.decisionId && op.revision === decision.revision && op.expected_seq === decision.answerSeq) {
      return { ...decision, answerSeq: 9, settled: true, status: "answered", effectiveOption: op.option_id };
    }
    throw new Error("Vote sequence changed");
  });
  expect(await store.answerDecision("review", "publish")).toMatchObject({ state: "committed", settled: true });
  expect(store.state.decisions).toMatchObject([{ id: "review", lockedOption: "publish", answerSeq: 9, status: "decided" }]);
});
