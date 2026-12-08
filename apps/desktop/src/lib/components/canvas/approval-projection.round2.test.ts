import { cleanup, fireEvent, render, screen, within } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import RightPane from "../right/RightPane.svelte";
import ReadingRoom from "../views/ReadingRoom.svelte";
import ApprovalCard from "./ApprovalCard.svelte";
import Approvals from "../../../test/components/ProjectApprovals.svelte";

const item = {
  turnId: "one",
  requestId: "r",
  projectId: "repo",
  subThreadId: null,
  toolName: "Edit",
  summary: "Edit readme",
  detail: "",
  expiresAt: null,
};
beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "repo";
  daemon.connection.phase = "idle";
  ui.setRightTab("lawh");
  daemon.approvals = [item, { ...item, requestId: "s" }, { ...item, turnId: "two" }];
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
  ui.closeView();
});
it.each(["dock", "reading", "decisions"])(
  "removes only the confirmed turn/request pair from the %s surface",
  async (surface) => {
    const response = vi
      .spyOn(daemon, "request")
      .mockRejectedValueOnce(new Error("try again"))
      .mockResolvedValue({});
    if (surface === "dock") render(Approvals, { projectId: "repo", subThreadId: null });
    else if (surface === "reading") render(ReadingRoom);
    else render(RightPane);
    const row = within(screen.getAllByTestId("approval-card")[0]!);
    await fireEvent.click(row.getByTestId("approval-deny"));
    expect(row.getByRole("alert")).toBeVisible();
    expect(screen.getAllByTestId("approval-card")).toHaveLength(3);
    await fireEvent.click(row.getByTestId("approval-approve"));
    expect(response).toHaveBeenLastCalledWith("daemon_call", {
      op: { op: "provider_approval_respond", turn_id: "one", request_id: "r", decision: "allow_once" },
    });
    expect(
      screen
        .getAllByTestId("approval-card")
        .map((el) => [el.dataset["approvalTurn"], el.dataset["approvalRequest"]]),
    ).toEqual([
      ["one", "s"],
      ["two", "r"],
    ]);
  },
);
it("shows file-level additions and deletions, expands the full patch and copies its original text", async () => {
  vi.useFakeTimers();
  const detail = [
    "*** Begin Patch",
    "*** Update File: first.md",
    "@@ change",
    " shared",
    "-before",
    ...Array.from({ length: 15 }, (_, i) => "+new " + i),
    "*** Delete File: second.md",
    "-obsolete",
    "*** End Patch",
  ].join("\n");
  let copied = "";
  vi.stubGlobal(
    "navigator",
    Object.create(navigator, {
      clipboard: {
        value: {
          writeText: async (value: string) => {
            copied = value;
          },
        },
      },
    }),
  );
  render(ApprovalCard, { approval: { ...item, detail, toolName: "apply_patch" }, now: 0 });
  const diff = screen.getByTestId("approval-edit-diff");
  expect(diff).toHaveTextContent("first.md");
  expect(diff).not.toHaveTextContent("obsolete");
  const expand = screen.getByTestId("approval-show-full");
  await fireEvent.click(expand);
  expect(diff).toHaveTextContent("second.md");
  expect(diff).toHaveTextContent("obsolete");
  await fireEvent.click(expand);
  expect(diff).not.toHaveTextContent("obsolete");
  const copy = screen.getByTestId("approval-copy");
  const original = copy.textContent;
  await fireEvent.click(copy);
  expect(copied).toBe(detail);
  expect(copy.textContent).not.toBe(original);
  await vi.advanceTimersByTimeAsync(1500);
  expect(copy.textContent).toBe(original);
});
it.each([
  ["set_cookie", "Set a cookie"],
  ["redirect", "Redirected the request"],
  ["auth_challenge", "Asked to sign in"],
  ["flagged_send", "Was sent private data after a warning"],
  ["unknown", "Asked to sign in"],
])("opens site settings and dismisses only this project's %s notice", async (reason, copy) => {
  const notice = { id: "notice", projectId: "repo", reason, list: "block" as const, sites: 1 };
  daemon.callerInfo = [notice, { ...notice, id: "other", projectId: "other" }];
  render(Approvals, { projectId: "repo" });
  expect(screen.getByTestId("caller-info-body")).toHaveTextContent(copy);
  await fireEvent.click(screen.getByTestId("caller-info-review"));
  expect(ui.settingsPage).toBe("net-hosts");
  await fireEvent.click(screen.getByTestId("caller-info-dismiss"));
  expect(screen.queryByTestId("caller-info-card")).toBeNull();
  expect(daemon.callerInfo.map((n) => n.id)).toEqual(["other"]);
});
