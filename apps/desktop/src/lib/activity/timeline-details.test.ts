import { cleanup, render, screen, within } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../stores/daemon.svelte";
import { initialDaemonState } from "../stores/reducer";
import { type ActivityCategory } from "./model";
import ActivityView from "./ActivityView.svelte";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("explains when no project has been selected", () => {
  daemon.state = initialDaemonState();
  render(ActivityView);
  expect(screen.getByText(/choose a project|select a project/i)).toBeInTheDocument();
  expect(screen.queryByTestId("activity-list")).toBeNull();
});

it("preserves a row for each activity kind and labels an automatic decision without a decision record", async () => {
  daemon.state = initialDaemonState();
  daemon.state.projects = [{ id: "example", name: "Project", status: "idle", registered: true,
    scratch: false, branch: null, pr: null, currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false }];
  daemon.state.activeProjectId = "example";
  const rows = {
    message: "Message sent", run: "Run changed", agent: "Agent joined", decision: "Decision saved",
    approval: "Approval submitted", change: "File edited", error: "Check failed", account: "Account selected",
    usage: "Usage recorded", completion: "Request settled",
  } satisfies Record<ActivityCategory, string>;
  const items = Object.entries(rows).map(([category, title], i) => ({
    id: category, category, seq: String(i + 1), project_id: "example", at: "2026-01-01T08:00:00Z", title,
    tamma_decided: category === "decision",
  }));
  vi.spyOn(daemon, "call").mockResolvedValue({ items });
  render(ActivityView);
  const list = await screen.findByTestId("activity-list");
  for (const title of Object.values(rows)) expect(within(list).getByRole("button", { name: title })).toBeInTheDocument();
  expect(within(list).getByText("Tamma")).toBeInTheDocument();
});
