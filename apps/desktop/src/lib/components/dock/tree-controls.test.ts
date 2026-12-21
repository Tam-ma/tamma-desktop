import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import ThreadTreeInspector from "./ThreadTreeInspector.svelte";

async function tree() {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "p";
  const children = [{ thread_id: "finished", title: "Completed stage", workspace_mode: "worktree", work_state: "completed" }];
  const root = { thread_id: "parent", project_id: "p", title: "Main thread", children };
  const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: { op: string; role?: string; task?: string } };
    switch (op.op) {
      case "thread_list": return { threads: [root] };
      case "thread_tree": return { root };
      case "thread_merge_back": return { diff: { landing: "ready_to_merge", branch: "refs/heads/feature",
        message: "Merge this branch after checking the changes." } };
      case "thread_cancel": return { outcomes: [{ thread_id: "finished", outcome: "preserved_dirty",
        detail: { reason: "kept", nested_repositories: '"vendored"' } }] };
      case "thread_fork":
        children.push({ thread_id: "child", title: op.task!, workspace_mode: "worktree", work_state: "running" });
        return {};
      default: throw new Error("Unexpected tree operation " + op.op);
    }
  });
  render(ThreadTreeInspector);
  await screen.findByTestId("tree-fork-parent");
  return request;
}
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("forks with the person's role and task, then renders the new child from the refreshed tree", async () => {
  const request = await tree();
  await fireEvent.click(screen.getByTestId("tree-fork-parent"));
  await fireEvent.change(screen.getByLabelText("Fork role"), { target: { value: "tester" } });
  await fireEvent.input(screen.getByLabelText("Fork task"), { target: { value: "  Verify pagination  " } });
  await fireEvent.click(screen.getByTestId("tree-fork-submit"));
  expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "thread_fork", parent_thread_id: "parent",
    role: "tester", task: "Verify pagination" } });
  expect(await screen.findByTestId("tree-select-child")).toHaveTextContent("Verify pagination");
  await fireEvent.click(screen.getByRole("button", { name: "Collapse Main thread" }));
  expect(screen.queryByTestId("tree-select-child")).toBeNull();
  await fireEvent.click(screen.getByRole("button", { name: "Expand Main thread" }));
  expect(screen.getByTestId("tree-select-child")).toBeVisible();
});

it("shows a copyable local merge command only when the completed worktree still needs landing", async () => {
  const request = await tree();
  await fireEvent.click(screen.getByTestId("tree-merge-finished"));
  expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "thread_merge_back", thread_id: "finished" } });
  expect(screen.getByTestId("ready-to-merge-command")).toHaveTextContent("git merge feature");
  expect(screen.getByTestId("ready-to-merge-message")).toHaveTextContent("after checking the changes");
  expect(screen.queryByRole("status")).toBeNull();
});

it("says which nested repository kept a cancelled thread's checkout", async () => {
  await tree();
  await fireEvent.click(screen.getByTestId("tree-cancel-parent"));
  expect(await screen.findByRole("status")).toHaveTextContent('"vendored"');
});
