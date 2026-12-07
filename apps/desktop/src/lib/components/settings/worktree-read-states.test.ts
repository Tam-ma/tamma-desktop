import { cleanup, render, screen, within } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import ProjectsSection from "./ProjectsSection.svelte";

beforeEach(() => {
  daemon.state = initialDaemonState();
  daemon.connection.phase = "connected";
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it.each([null, "unavailable-link"])("displays a PR number without a usable host link, variant %#", async prUrl => {
  vi.spyOn(daemon, "request").mockResolvedValue({ worktrees: [
    { worktree_id: "one", pr_number: 12, pr_url: prUrl, ahead: 2 },
    { worktree_id: "two", behind: 3 },
  ] });
  render(ProjectsSection, { show: "worktrees" });
  const first = await screen.findByTestId("worktree-row-one");
  expect(first).toHaveTextContent("Detached HEAD");
  expect(within(first).getByTestId("worktree-pr")).toHaveTextContent("12");
  expect(within(first).queryByRole("button")).toBeNull();
  expect(within(first).getByTestId("worktree-ahead-behind")).toHaveTextContent("↑2 ↓0");
  const second = screen.getByTestId("worktree-row-two");
  expect(within(second).getByTestId("worktree-ahead-behind")).toHaveTextContent("↑0 ↓3");
  expect(within(second).queryByTestId("worktree-dirty-dot")).toBeNull();
  expect(within(second).queryByTestId("worktree-pr")).toBeNull();
});

it("shows the empty list when the host has no registered worktrees", async () => {
  vi.spyOn(daemon, "request").mockResolvedValue({ worktrees: [] });
  render(ProjectsSection, { show: "worktrees" });
  expect(await screen.findByText("No registered worktrees.")).toBeVisible();
  expect(screen.queryByText("Worktrees are unavailable.")).toBeNull();
});

it.each([[{ code: "GIT.NOT_FOUND" }, true], [new Error("Timed out"), false]] as const)(
  "distinguishes missing Git from other worktree read errors, case %#", async (error, missingGit) => {
    vi.spyOn(daemon, "request").mockRejectedValue(error);
    render(ProjectsSection, { show: "worktrees" });
    expect(await screen.findByText("Worktrees are unavailable.")).toBeVisible();
    expect(Boolean(screen.queryByTestId("tool-install-help-git"))).toBe(missingGit);
    expect(screen.queryByText("No registered worktrees.")).toBeNull();
  },
);
