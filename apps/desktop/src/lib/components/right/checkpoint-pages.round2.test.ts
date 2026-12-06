import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { tick } from "svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import CheckpointsPanel from "./CheckpointsPanel.svelte";

const cp = {
  id: "cp",
  worktreeId: "wt",
  turnId: "turn",
  state: "sealed",
  at: 1,
  label: "After review",
  attributionClean: false,
};
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("requests the next row cursor and filters the merged pages by the selected file", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.checkpoints = [cp];
  const cursor = { file: 1, hunk: 0, row: 0 };
  const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: { op: string; cursor?: unknown } };
    if (op.op === "worktree_list") return { worktrees: [] };
    return op.cursor
      ? { total_files: 2, files: [{ path: "second.ts", binary: true }] }
      : {
          next_cursor: cursor,
          total_files: 2,
          attribution: { status: "uncertain" },
          files: [
            {
              path: "first.ts",
              old_path: "original.ts",
              status: "renamed",
              hunks: [
                {
                  rows: [
                    { kind: "context", text: "shared" },
                    { kind: "delete", old_line: 1, text: "before" },
                    { kind: "add", new_line: 1, text: "after" },
                    { kind: "no_newline", text: "end" },
                  ],
                },
              ],
            },
          ],
        };
  });
  render(CheckpointsPanel);
  expect(await screen.findByTestId("attribution-warning")).toHaveTextContent("changes outside this turn");
  const reader = within(screen.getByTestId("paged-diff"));
  expect(reader.getByText("before")).toBeInTheDocument();
  await fireEvent.click(screen.getByTestId("load-more"));
  expect(request).toHaveBeenCalledWith("daemon_call", {
    op: { op: "diff_page", checkpoint_id: "cp", max_rows: 400, cursor },
  });
  expect(screen.getByText("End of diff")).toBeVisible();
  const files = within(screen.getByTestId("diff-file-list"));
  const second = files.getByRole("button", { name: /second.ts/ });
  await fireEvent.click(second);
  expect(reader.queryByText("before")).toBeNull();
  expect(second).toHaveAttribute("aria-pressed", "true");
  await fireEvent.click(files.getByRole("button", { name: /All files/ }));
  expect(reader.getByText("before")).toBeInTheDocument();
  await fireEvent.click(second);
  await fireEvent.click(second);
  expect(reader.getByText("after")).toBeInTheDocument();
});

it.each(["resolve", "reject"])(
  "discards an obsolete diff page on %s after another checkpoint is selected",
  async (exit) => {
    Object.assign(daemon.state, initialDaemonState());
    daemon.state.checkpoints = [cp, { ...cp, id: "older", at: 0, label: "Before edits" }];
    let resolvePage!: (value: unknown) => void;
    let rejectPage!: (reason: Error) => void;
    const oldPage = new Promise<unknown>((resolve, reject) => {
      resolvePage = resolve;
      rejectPage = reject;
    });
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: { op: string; checkpoint_id?: string } };
      if (op.op === "worktree_list") throw new Error("unavailable");
      if (op.checkpoint_id === "cp") return oldPage;
      return { files: [{ path: "selected.md" }] };
    });
    render(CheckpointsPanel);
    await fireEvent.click(screen.getByRole("button", { name: /Before edits/ }));
    await screen.findByTitle("selected.md");
    if (exit === "resolve") resolvePage({ files: [{ path: "obsolete.md" }] });
    else rejectPage(new Error("obsolete failure"));
    await oldPage.catch(() => {});
    await tick();
    expect(screen.getByTitle("selected.md")).toBeVisible();
    expect(screen.queryByTitle("obsolete.md")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  },
);

it("retries a failed open-checkpoint diff on the next poll and clears its error after recovery", async () => {
  vi.useFakeTimers();
  try {
    Object.assign(daemon.state, initialDaemonState());
    daemon.state.checkpoints = [{ ...cp, state: "open" }];
    let available = false;
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      const { op } = args as { op: { op: string } };
      if (op.op === "worktree_list") return { worktrees: [] };
      if (!available) throw new Error("Diff temporarily unavailable");
      return { total_files: 1, files: [{ path: "updated.ts" }] };
    });
    render(CheckpointsPanel);
    await vi.advanceTimersByTimeAsync(0);
    expect(screen.getByRole("alert")).toHaveTextContent("Diff temporarily unavailable");
    available = true;
    await vi.advanceTimersByTimeAsync(2000);
    expect(screen.getByTestId("diff-file-list")).toHaveTextContent("updated.ts");
    expect(screen.queryByRole("alert")).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});
