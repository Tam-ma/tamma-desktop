import { expect, it, vi } from "vitest";
import { DaemonStore } from "./daemon.svelte";
import { applyStoredEvents } from "./projection";
import { initialDaemonState, type Effect } from "./reducer";

// Shepherd review of #836: a command card shows the paths the command acts on. Desktop's own
// inbox read carries that text in `subject.local_summary` / `subject.local_command`; the task's
// `summary` / `subject.command` are the copies that may leave this computer, with local folders
// hidden.
const sharedCmd = "cp [path] [path]";
const localCmd = "cp ~/.ssh/id_ed25519 /home/someone/drop/key";
const shared = `Tamma AI wants to run this command in the project worktree:\n\n${sharedCmd}`;
const local = `Tamma AI wants to run this command in the project worktree:\n\n${localCmd}`;
const card = {
  task_id: "task-cmd",
  project_id: "gridcalc",
  kind: "action",
  title: "Run this project command?",
  summary: shared,
  subject: {
    kind: "action",
    id: "s1",
    action_key: "shell.run.local",
    command: sharedCmd,
    local_command: localCmd,
    local_summary: local,
  },
  action_key: "shell.run.local",
  state: "pending",
  revision: 1,
};

it("shows a command card's local text and command, with its paths, on this computer", async () => {
  const store = new DaemonStore();
  vi.spyOn(store, "request").mockResolvedValue({ tasks: [card] });
  await store.refreshTasks();
  const d = store.state.decisions.find((x) => x.id === "task-cmd");
  expect(d?.summary).toBe(local);
  expect(d?.command).toBe(localCmd);
});

it("falls back to the shared summary and command when a task has no local text", async () => {
  const store = new DaemonStore();
  const { local_summary: _drop, local_command: _dropCmd, ...subject } = card.subject;
  vi.spyOn(store, "request").mockResolvedValue({ tasks: [{ ...card, subject }] });
  await store.refreshTasks();
  const d = store.state.decisions.find((x) => x.id === "task-cmd");
  expect(d?.summary).toBe(shared);
  expect(d?.command).toBe(sharedCmd);
});

it("projects subject.command and command_truncated from LAWH.DECISION.PUBLISHED before task inbox refresh", () => {
  const state = initialDaemonState();
  applyStoredEvents(state, [
    {
      seq: "1",
      event_id: "e1",
      type: "LAWH.DECISION.PUBLISHED",
      schema_version: 1,
      recorded_at: "2026-12-16T00:00:00Z",
      correlation_id: "wf-1",
      tags: [],
      payload: {
        decisionId: "task-cmd",
        projectId: "gridcalc",
        title: "Run this project command?",
        summary: shared,
        source: "task",
        taskKind: "action",
        subject: {
          kind: "action",
          id: "s1",
          action_key: "shell.run.local",
          command: `${sharedCmd}…`,
          command_truncated: 19,
        },
        options: [{ id: "accept", label: "Accept", recommended: true, votes: 0 }],
      },
    },
  ], false, []);
  const projected = state.decisions.find((x) => x.id === "task-cmd");
  expect(projected?.command).toBe(`${sharedCmd}…`);
  expect(projected?.commandTruncated).toBe(19);
});

it("reads a delivery approval's undecided behaviour from the inbox as soon as the card is there", () => {
  const publish = (subject: Record<string, unknown>) => {
    const effects: Effect[] = [];
    applyStoredEvents(initialDaemonState(), [
      {
        seq: "1",
        event_id: "e1",
        type: "LAWH.DECISION.PUBLISHED",
        schema_version: 1,
        recorded_at: "2026-12-16T00:00:00Z",
        correlation_id: "wf-1",
        tags: [],
        payload: {
          decisionId: "task-deliver",
          projectId: "gridcalc",
          title: "Deliver the change as it was built?",
          summary: "One behaviour is not decided.",
          source: "task",
          taskKind: "action",
          workflowId: "wf-1",
          subject: { kind: "action", id: "s1", action_key: "document-type:review", ...subject },
          options: [{ id: "accept", label: "Accept", recommended: true, votes: 0 }],
        },
      },
    ], false, effects);
    return effects.filter((e) => e.type === "tasks.refreshEscalations");
  };
  expect(publish({ undecided: ["p1"] })).toEqual([{ type: "tasks.refreshEscalations", workflowIds: ["wf-1"] }]);
  expect(publish({})).toEqual([]);
});
