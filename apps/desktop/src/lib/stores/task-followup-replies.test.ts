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

it("hides Escalate on computer_only action cards and keeps it hidden across partial updates", async () => {
  const store = new DaemonStore();
  const computerOnlyTask = {
    task_id: "task-unconfined-check",
    project_id: "docs",
    kind: "action",
    title: "Run this project check without the sandbox lock?",
    state: "pending",
    revision: 1,
    severity: "always_escalate",
    subject: { kind: "action", action_key: "shell.run.local", computer_only: true, inline_wait: true },
  };
  const normalActionTask = {
    task_id: "task-normal-action",
    project_id: "docs",
    kind: "action",
    title: "Run shell command?",
    state: "pending",
    revision: 1,
    subject: { kind: "action", action_key: "shell.run.local", inline_wait: true },
  };
  const request = vi
    .spyOn(store, "request")
    .mockResolvedValueOnce({ tasks: [computerOnlyTask, normalActionTask] })
    // Partial update omitting `subject` must still keep `computerOnly` and hide `escalate`.
    .mockResolvedValueOnce({ tasks: [{ task_id: computerOnlyTask.task_id, revision: 2 }, normalActionTask] });

  await store.refreshTasks();
  const co = store.pendingDecisions.find(d => d.id === computerOnlyTask.task_id);
  const normal = store.pendingDecisions.find(d => d.id === normalActionTask.task_id);
  expect(co?.computerOnly).toBe(true);
  expect(co?.options.map(o => o.id)).toEqual(["accept", "request_revision", "reject"]);
  expect(normal?.options.map(o => o.id)).toEqual(["accept", "request_revision", "reject", "escalate"]);

  // Submitting `escalate` against a computer_only card is rejected locally before any RPC.
  expect(await store.answerDecision(computerOnlyTask.task_id, "escalate")).toMatchObject({
    state: "denied",
    code: "TASK.INVALID_OPTION",
  });
  expect(request).toHaveBeenCalledTimes(1);

  // Still hidden after a partial inbox update that omits `subject`.
  await store.refreshTasks();
  const coAfter = store.pendingDecisions.find(d => d.id === computerOnlyTask.task_id);
  expect(coAfter?.computerOnly).toBe(true);
  expect(coAfter?.options.map(o => o.id)).toEqual(["accept", "request_revision", "reject"]);
});

it("localizes unconfined check card text in English and Arabic and states the run-wide scope", async () => {
  const { i18n } = await import("../i18n/i18n.svelte");
  const { plainDecisionSummary, plainDecisionTitle } = await import("./projection");
  const store = new DaemonStore();
  const task = {
    task_id: "task-unconfined-check-copy",
    project_id: "docs",
    kind: "action",
    title: "Run this project check without the sandbox lock?",
    summary:
      "This check is not locked to the project copy on this computer. Approving lets this exact command run for the rest of this run, including after the agent edits files. Command: cargo test",
    state: "pending",
    revision: 1,
    severity: "normal",
    subject: {
      kind: "action",
      action_key: "shell.run.local",
      computer_only: true,
      inline_wait: true,
      unconfined_check: true,
      command: "cargo test",
      local_command: "cargo test",
    },
  };
  vi.spyOn(store, "request").mockResolvedValueOnce({ tasks: [task] });
  await store.refreshTasks();

  const card = store.pendingDecisions.find(d => d.id === task.task_id);
  expect(card?.computerOnly).toBe(true);
  expect(card?.unconfinedCheck).toBe(true);
  expect(card?.options.map(o => o.id)).toEqual(["accept", "request_revision", "reject"]);

  const prevLocale = i18n.locale;
  try {
    i18n.setLocale("en");
    const enTitle = plainDecisionTitle(card!.title, card);
    const enSummary = plainDecisionSummary(card!.summary, card);
    expect(enTitle).toContain("sandbox lock");
    expect(enSummary).toContain("this exact command");
    expect(enSummary).toContain("rest of this run");
    expect(enSummary).toContain("edits files");

    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    const arTitle = plainDecisionTitle(card!.title, card);
    const arSummary = plainDecisionSummary(card!.summary, card);
    expect(arTitle).toContain("قفل العزل");
    expect(arSummary).toContain("هذا الأمر بالضبط");
    expect(arSummary).toContain("لبقية هذا التشغيل");
    expect(arSummary).toContain("يعدّل الوكيل الملفات");
  } finally {
    i18n.setLocale(prevLocale);
  }
});
