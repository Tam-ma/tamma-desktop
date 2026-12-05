import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it } from "vitest";
import { addProjectDialog } from "../../shell/new-project.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import ProjectMenus from "./ProjectMenus.svelte";

const project = {
  id: "docs", name: "Documentation", scratch: false, branch: null, pr: null,
  status: "running" as const, currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false,
};

async function openMenu() {
  const trigger = screen.getByTestId("menu-project");
  trigger.focus();
  await fireEvent.keyDown(trigger, { key: "ArrowDown" });
  return screen.findByTestId("menu-project-activity");
}

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "idle";
  ui.view = "welcome";
  addProjectDialog.open = false;
});

afterEach(() => { cleanup(); ui.closeView(); addProjectDialog.open = false; });

it("selects a registered project, updates the menu title and opens its activity", async () => {
  daemon.state.projects = [project, { ...project, id: "old", name: "Old" }, { ...project, id: "scratch", scratch: true }];
  daemon.state.activeProjectId = "old";
  render(ProjectMenus);
  await openMenu();
  expect(screen.queryByTestId("menu-project-scratch")).toBeNull();
  await userEvent.click(screen.getByTestId("menu-project-docs"));
  expect(daemon.activeProject?.id).toBe("docs");
  expect(screen.getByTestId("menu-project")).toHaveTextContent("Documentation");
  expect(ui.view).toBe("orc");
  await openMenu();
  await userEvent.click(screen.getByTestId("menu-project-activity"));
  expect(ui.view).toBe("activity");
});

it("keeps activity disabled without a project and offers the folder dialog when connected", async () => {
  render(ProjectMenus);
  await openMenu();
  expect(screen.getByTestId("menu-project-activity")).toHaveAttribute("aria-disabled", "true");
  expect(screen.getByTestId("menu-project-add")).toHaveAttribute("aria-disabled", "true");
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  await userEvent.click(screen.getByTestId("menu-project-add"));
  expect(addProjectDialog.open).toBe(true);
  expect(addProjectDialog.option).toBe("folder");
});
