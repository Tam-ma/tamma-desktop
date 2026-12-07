import { cleanup, render, screen, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import ProjectsSection from "../settings/ProjectsSection.svelte";

vi.mock("../../shell/open-external", () => ({
  openExternal: vi.fn(async () => null),
}));
import { openExternal } from "../../shell/open-external";

function resetDaemon(live = true): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = live ? "connected" : "idle";
  daemon.state.live = live
    ? { state: "connected", daemon: null, reason: null }
    : { state: "disconnected", daemon: null, reason: "offline" };
}

describe("Settings → Projects worktree list", () => {
  beforeEach(() => {
    resetDaemon(true);
    vi.mocked(openExternal).mockClear();
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    resetDaemon(false);
  });

  it("groups worktrees by project and renders status, size, run/thread, and PR", async () => {
    daemon.state.projects = [
      {
        id: "proj-alpha",
        name: "Alpha",
        scratch: false,
        registered: true,
        branch: "main",
        pr: null,
        status: "idle",
        currentTask: "",
        activeSubThreads: 0,
        pendingDecisions: 0,
        completed: false,
      },
      {
        id: "proj-beta",
        name: "Beta",
        scratch: false,
        registered: true,
        branch: "main",
        pr: null,
        status: "idle",
        currentTask: "",
        activeSubThreads: 0,
        pendingDecisions: 0,
        completed: false,
      },
    ];

    vi.spyOn(daemon, "request").mockImplementation(async (cmd) => {
      if (cmd === "daemon_call") {
        return {
          worktrees: [
            {
              worktree_id: "wt-1",
              branch: "refs/heads/tamma/wf/run-7",
              generation: 2,
              ownership_state: "active",
              workflow_id: "run-7",
              dirty: true,
              ahead: 3,
              behind: 1,
              size_bytes: 2 * 1024 * 1024,
              size_approximate: false,
              project_id: "proj-alpha",
              thread_id: null,
              run_id: "run-7",
              pr_number: 19,
              pr_url: "https://github.com/org/alpha/pull/19",
            },
            {
              worktree_id: "wt-2",
              branch: "refs/heads/tamma/wf/th-4",
              generation: 1,
              ownership_state: "active",
              workflow_id: "th-4",
              dirty: false,
              ahead: 0,
              behind: 0,
              size_bytes: 4096,
              size_approximate: true,
              project_id: "proj-beta",
              thread_id: "th-4",
              run_id: null,
              pr_number: null,
              pr_url: null,
            },
          ],
        };
      }
      return {};
    });

    render(ProjectsSection, { props: { show: "worktrees" } });

    const alphaGroup = await screen.findByTestId("worktree-group-proj-alpha");
    expect(within(alphaGroup).getByText("Alpha")).toBeVisible();
    const row1 = within(alphaGroup).getByTestId("worktree-row-wt-1");
    expect(within(row1).getByText("tamma/wf/run-7")).toBeVisible();
    expect(within(row1).getByTestId("worktree-dirty-dot")).toBeVisible();
    expect(within(row1).getByTestId("worktree-ahead-behind")).toHaveTextContent("↑3 ↓1");
    expect(within(row1).getByTestId("worktree-size")).toHaveTextContent("2.0 MB");
    expect(within(row1).getByTestId("worktree-run")).toHaveTextContent("Request run-7");
    const prBtn = within(row1).getByTestId("worktree-pr");
    expect(prBtn).toHaveTextContent("PR #19");
    await userEvent.click(prBtn);
    expect(openExternal).toHaveBeenCalledWith("https://github.com/org/alpha/pull/19");

    const betaGroup = screen.getByTestId("worktree-group-proj-beta");
    expect(within(betaGroup).getByText("Beta")).toBeVisible();
    const row2 = within(betaGroup).getByTestId("worktree-row-wt-2");
    expect(within(row2).getByTestId("worktree-clean-dot")).toBeVisible();
    expect(within(row2).getByTestId("worktree-ahead-behind")).toHaveTextContent("↑0 ↓0");
    expect(within(row2).getByTestId("worktree-size")).toHaveTextContent("~4.0 KB");
    expect(within(row2).getByTestId("worktree-thread")).toHaveTextContent("Thread th-4");
  });
});
