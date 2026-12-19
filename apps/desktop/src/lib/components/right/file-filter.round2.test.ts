import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it } from "vitest";
import { tick } from "svelte";
import type { DiffFile, DiffLine } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import RightPane from "./RightPane.svelte";

afterEach(cleanup);
it("shows all four file statuses and resets the file filter when a newer turn omits that path", async () => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "project";
  daemon.connection.phase = "idle";
  ui.setShowDiffPrTab(true);
  ui.setRightTab("diff");
  const lineKind = { added: "add", deleted: "del", modified: "ctx", renamed: "hunk" } satisfies Record<
    DiffFile["status"],
    DiffLine["kind"]
  >;
  const files = Object.entries(lineKind).map(
    ([status, kind]): DiffFile => ({
      status: status as DiffFile["status"],
      path: "src/" + status,
      additions: kind === "add" ? 1 : 0,
      deletions: kind === "del" ? 1 : 0,
      lines: [
        {
          id: status,
          kind,
          oldNo: kind === "add" ? null : 1,
          newNo: kind === "del" ? null : 1,
          text: "line-" + status,
        },
      ],
    }),
  );
  const initial = { id: "one", projectId: "project", scope: "turn" as const, at: 1, label: "First turn", files };
  daemon.state.diffs = [initial];
  render(RightPane);
  const viewer = screen.getByTestId("diff-viewer");
  for (const file of files) expect(viewer).toHaveTextContent(file.lines[0]!.text);
  await fireEvent.click(screen.getByRole("button", { name: "added" }));
  expect(viewer).toHaveTextContent("line-added");
  expect(viewer).not.toHaveTextContent("line-deleted");
  await fireEvent.click(screen.getByRole("button", { name: /All 4/ }));
  expect(viewer).toHaveTextContent("line-deleted");
  await fireEvent.click(screen.getByRole("button", { name: "added" }));
  daemon.state.diffs.push({ ...initial, at: 2, id: "two", label: "Second turn", files: files.slice(1) });
  await tick();
  expect(screen.queryByTitle("src/added")).toBeNull();
  expect(viewer).toHaveTextContent("line-modified");
  expect(screen.getByRole("button", { name: /All 3/ })).toHaveAttribute("aria-pressed", "true");
});
