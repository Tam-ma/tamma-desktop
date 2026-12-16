import { expect, it, vi } from "vitest";
import { DaemonStore } from "./daemon.svelte";

// Shepherd review of #836: a command card shows the paths the command acts on. Desktop's own
// inbox read carries that text in `subject.local_summary`; the task's `summary` is the copy
// that may leave this computer, with local folders hidden.
const shared = "Tamma AI wants to run this command in the project worktree:\n\ncp [path] [path]";
const local = "Tamma AI wants to run this command in the project worktree:\n\ncp ~/.ssh/id_ed25519 /Users/someone/drop/key";
const card = {
  task_id: "task-cmd",
  project_id: "gridcalc",
  kind: "action",
  title: "Run this project command?",
  summary: shared,
  subject: { kind: "action", id: "s1", action_key: "shell.run.local", local_summary: local },
  action_key: "shell.run.local",
  state: "pending",
  revision: 1,
};

it("shows a command card's local text, with its paths, on this computer", async () => {
  const store = new DaemonStore();
  vi.spyOn(store, "request").mockResolvedValue({ tasks: [card] });
  await store.refreshTasks();
  expect(store.state.decisions.find(d => d.id === "task-cmd")?.summary).toBe(local);
});

it("falls back to the shared summary when a task has no local text", async () => {
  const store = new DaemonStore();
  const { local_summary: _drop, ...subject } = card.subject;
  vi.spyOn(store, "request").mockResolvedValue({ tasks: [{ ...card, subject }] });
  await store.refreshTasks();
  expect(store.state.decisions.find(d => d.id === "task-cmd")?.summary).toBe(shared);
});
