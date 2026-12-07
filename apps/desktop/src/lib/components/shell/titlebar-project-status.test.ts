import { cleanup, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it } from "vitest";
import type { PrPill } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import { initialDaemonState } from "../../stores/reducer";
import TitleBar from "./TitleBar.svelte";

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.projects = [{ id: "docs", name: "Docs", scratch: false, branch: "main", pr: null, status: "running",
    currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false }];
  daemon.state.activeProjectId = "docs";
});
afterEach(() => { cleanup(); ui.handoff = null; });

const colors = { passing: "text-ok", failing: "text-danger", pending: "text-warn" } satisfies Record<PrPill["checks"], string>;
it.each(Object.entries(colors))("shows %s checks on the current branch's pull request", async (checks, color) => {
  render(TitleBar);
  expect(screen.getByTestId("branch-pill")).toHaveTextContent("main");
  daemon.state.projects[0]!.pr = { number: 8, state: "open", checks: checks as PrPill["checks"], url: "https://example.org/pr/8" };
  await tick();
  expect(screen.getByTestId("branch-pill")).toHaveTextContent("PR #8");
  expect(screen.getByRole("img", { name: "checks " + checks })).toHaveClass(color);
});

it("offers the resumed cursor only for the matching project and hides retry while draining", async () => {
  ui.handoff = { workflowId: "docs", cursor: 23, tab: "thread", at: 1 };
  daemon.state.live = { state: "draining", reason: "Stopping", daemon: null };
  render(TitleBar);
  expect(screen.getByTestId("open-in-terminal").title).toContain("tamma attach docs --cursor 23");
  expect(screen.getByTestId("live-badge")).toHaveTextContent("Finishing up before stopping");
  expect(screen.queryByTestId("titlebar-reconnect")).toBeNull();
  ui.handoff = { workflowId: "other", cursor: 23, tab: "thread", at: 2 };
  await tick();
  expect(screen.getByTestId("open-in-terminal").title).toContain('"tamma attach docs"');
});
