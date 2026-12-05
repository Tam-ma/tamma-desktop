import { afterEach, beforeEach, expect, it } from "vitest";
import { daemon } from "../stores/daemon.svelte";
import { initialDaemonState } from "../stores/reducer";
import { ui } from "../stores/ui.svelte";
import { openThread } from "./navigate";

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.projects = ["first", "second"].map(id => ({ id, name: id, scratch: false, branch: null,
    pr: null, status: "running", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false }));
  daemon.state.activeProjectId = "first";
  daemon.state.subThreads = [{ id: "child", projectId: "second", agent: "reviewer", title: "Review", status: "waiting", lines: [] }];
  ui.view = "inbox";
});
afterEach(() => {
  ui.closeView();
  ui.treeSelection = null;
  ui.dockTab = null;
  ui.setDockPanel("threads");
});

it.each(["second", "child", "detached", ""])("opens the destination for '%s' and clears only its unread indicator", id => {
  daemon.state.unreadAgentMessages = { [id]: ["new"], first: ["unrelated"] };
  openThread(id);
  expect(daemon.hasUnreadAgentMessages("first")).toBe(true);
  expect(daemon.hasUnreadAgentMessages(id)).toBe(id === "");
  expect(ui.view).toBe(id ? "orc" : "inbox");
  expect(daemon.state.activeProjectId).toBe(id === "second" || id === "child" ? "second" : "first");
  if (id === "child") {
    expect(ui.dockPanel).toBe("threads");
    expect(ui.dockTab).toBe("child");
  }
  if (id === "detached") {
    expect(ui.dockPanel).toBe("tree");
    expect(ui.treeSelection).toBe("detached");
  }
});
