import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import SubThreadDock from "./SubThreadDock.svelte";
import DockStrip from "./DockStrip.svelte";

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "project";
  daemon.state.subThreads = (["running", "waiting", "error", "done"] as const).map(status => ({
    id: status, status, projectId: "project", title: status, agent: status, lines: [],
  }));
  ui.dockSplit = false;
  ui.dockSplitTab = null;
  ui.dockTab = null;
  ui.setDockPanel("threads");
  ui.setDockMode("open");
});
afterEach(cleanup);

it("alt-click replaces only the secondary view and marks the selected thread read", async () => {
  daemon.state.unreadAgentMessages = { error: ["unread"] };
  render(SubThreadDock);
  await fireEvent.click(screen.getByTestId("dock-tab-waiting"));
  await fireEvent.click(screen.getByTestId("dock-split"));
  await fireEvent.click(screen.getByTestId("dock-tab-error"), { altKey: true });
  expect(screen.getAllByTestId("subthread-view").map(v => v.dataset["subthread"])).toEqual(["waiting", "error"]);
  expect(daemon.hasUnreadAgentMessages("error")).toBe(false);
  await fireEvent.click(screen.getByTestId("dock-split"));
  expect(screen.getByTestId("subthread-view")).toHaveAttribute("data-subthread", "waiting");
});

it("maximizes, restores, collapses and expands the dock with current active counts", async () => {
  const dock = render(SubThreadDock);
  await fireEvent.click(screen.getByTestId("dock-maximize"));
  expect(ui.dockMode).toBe("maximized");
  await fireEvent.click(screen.getByTestId("dock-maximize"));
  expect(ui.dockMode).toBe("open");
  await fireEvent.click(screen.getByTestId("dock-collapse"));
  expect(ui.dockMode).toBe("collapsed");
  dock.unmount();
  render(DockStrip);
  const strip = screen.getByRole("button", { name: "Expand sub-agent panel" });
  expect(strip).toHaveTextContent(/1 running\s*1 waiting\s*1 error/);
  await fireEvent.click(strip);
  expect(ui.dockMode).toBe("open");
});
