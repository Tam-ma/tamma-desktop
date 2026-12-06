import { expect, it, vi } from "vitest";
import { DaemonStore } from "./daemon.svelte";

const first = { task_id: "task-review", project_id: "docs", kind: "acceptance", title: "Review docs", state: "pending", revision: 3 };
const followup = { task_id: "task-next", project_id: "docs", kind: "escalation", title: "Review the open question", state: "pending", revision: 1 };

it.each([false, true])("publishes a confirmed escalation and settles its parent (follow-up already present: %s)", async existing => {
  const store = new DaemonStore();
  vi.spyOn(store, "request").mockImplementation(async (_cmd, args) => {
    if (!("op" in args)) throw new Error("Unexpected host request");
    const op = args.op;
    if (op.op === "task_inbox") return { tasks: existing ? [first, followup] : [first] };
    if (op.op !== "task_respond" || op.task_id !== first.task_id || op.expected_revision !== 3 || op.response !== "escalate" || op.reason !== "More context needed") throw new Error("Unexpected task answer");
    return {
      task: { ...first, state: "resolved", revision: 4, response: { decision: "escalate", reason: "More context needed" } },
      escalation_task: { ...followup, revision: 2 },
    };
  });
  await store.refreshTasks();
  expect(await store.answerDecision(first.task_id, "escalate", { notes: " More context needed " })).toMatchObject({ state: "committed", settled: true });
  expect(store.pendingDecisions.map(d => [d.id, d.taskRevision])).toEqual([["task-next", 2]]);
  expect(store.state.decisions.find(d => d.id === "task-review")).toMatchObject({ status: "decided", lockedOption: "escalate", taskRevision: 4 });
});

it("keeps the first confirmed task answer when an older pending reply comes back", async () => {
  const store = new DaemonStore();
  vi.spyOn(store, "request").mockResolvedValueOnce({ tasks: [first] })
    .mockResolvedValueOnce({ task: { ...first, state: "resolved", revision: 4, response: { decision: "accept" } } })
    .mockResolvedValueOnce({ tasks: [{...first, revision: 4}, null] });
  await store.refreshTasks();
  await store.answerDecision(first.task_id, "accept");
  const reread = await store.refreshTasks();
  expect(reread).toMatchObject([{ id: first.task_id, status: "decided", lockedOption: "accept", taskRevision: 4 }]);
  expect(store.pendingDecisions).toEqual([]);
});

it("keeps the acceptance options for a confirmed commit-and-push review across partial inbox updates", async () => {
  const store = new DaemonStore();
  const details = {
    kind: "git-commit-push", id: "hooks", commit: false, hook_level: 3, hook_files: ["notes.txt", null],
    hook_commands: { commands: [{ command: "check notes", level: 2 }, { hook: "post-commit", command: "review", level: 3 }, { command: 1 }, null], opaque: ["unknown"] },
  };
  vi.spyOn(store, "request").mockResolvedValueOnce({ tasks: [{ ...first, subject: details }] })
    .mockResolvedValueOnce({ tasks: [{ task_id: first.task_id, revision: 4 }] });
  await store.refreshTasks();
  const [reread] = await store.refreshTasks();
  expect(reread).toMatchObject({ projectId: "docs", taskKind: "acceptance", taskRevision: 4, commitPush: true, commitPushOnly: true,
    commitPushHooks: true, hookLevel: 3, hookFiles: ["notes.txt"], hookOpaque: 1,
    hookCommands: [{ hook: "", command: "check notes", level: 2 }, { hook: "post-commit", command: "review", level: 3 }] });
  expect(store.pendingDecisions[0]?.options.map(o => o.id)).toContain("accept");
});

it("rejects a stale option before sending it to the daemon and leaves the card pending", async () => {
  const store = new DaemonStore();
  const request = vi.spyOn(store, "request").mockResolvedValue({ tasks: [first] });
  await store.refreshTasks();
  expect(await store.answerDecision(first.task_id, "old_option")).toMatchObject({ state: "denied", code: "TASK.INVALID_OPTION" });
  expect(store.pendingDecisions[0]?.taskRevision).toBe(3);
  expect(request).toHaveBeenCalledTimes(1);
});
