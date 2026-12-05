import { afterEach, expect, it, vi } from "vitest";
import { tick } from "svelte";
import { ui, UiStore, visibleRightTabs, prefersReducedMotion } from "../stores/ui.svelte";
import { openInTerminal } from "./actions";
import { addProject, addProjectFromPath } from "./add-project";
import { addProjectTargets, thisComputer } from "./add-project-target.svelte";
import { newWorkflow } from "./quit";

afterEach(() => {
  vi.unstubAllGlobals();
  localStorage.clear();
});

it("copies the resumable command or shows it when clipboard access is unavailable", async () => {
  const state = new UiStore(null);
  let clipboard = "";
  vi.stubGlobal("navigator", { clipboard: { writeText: async (text: string) => { clipboard = text; } } });
  await openInTerminal("run-8", 0, state);
  expect(clipboard).toBe("tamma attach run-8 --cursor 0");
  expect(state.notice?.message).toContain('Copied "' + clipboard + '"');
  vi.stubGlobal("navigator", {});
  await openInTerminal("run-8", 0, state);
  expect(state.notice?.message).toContain('Run "' + clipboard + '"');
  expect(await openInTerminal("", 0, state)).toBeNull();
  expect(state.notice?.level).toBe("error");
});

it("moves focus back to the workflow composer from settings", async () => {
  const input = document.createElement("textarea");
  input.id = "workflow-composer";
  document.body.appendChild(input);
  try {
    ui.openSettings();
    newWorkflow();
    await tick();
    expect(ui.view).toBe("orc");
    expect(input).toHaveFocus();
  } finally {
    input.remove();
  }
});

it("gives the same offline refusal from the folder picker and the pasted-path entry point", async () => {
  const notice = await addProject();
  expect(notice).toMatchObject({ level: "error", message: expect.any(String) });
  expect(await addProjectFromPath("/workspace/repo")).toEqual(notice);
});

it("preserves a dock split across reload and brings repeated checkpoint requests into view", () => {
  const state = new UiStore(localStorage);
  const before = state.dockSplit;
  state.toggleDockSplit();
  expect(new UiStore(localStorage).dockSplit).toBe(!before);
  state.zen = true;
  state.rightOpen = false;
  const request = state.focusCheckpointRequest;
  state.openCheckpoint("checkpoint");
  state.openCheckpoint("checkpoint");
  expect(state.focusCheckpointRequest).toBe(request + 2);
  expect(state.focusCheckpoint).toBe("checkpoint");
  expect(state.showRight).toBe(true);
  expect(state.rightTab).toBe("diff");
});

it.each([
  [[], ["lawh", "diff"]],
  [["browser"], ["lawh", "browser", "diff"]],
  [["simulator"], ["lawh", "simulator", "diff"]],
  [["browser", "simulator"], ["lawh", "browser", "simulator", "diff"]],
])("lists only reachable right tabs with flags %j", (flags, tabs) => {
  expect(visibleRightTabs(flags)).toEqual(tabs);
});

it.each([true, false])("reads the system reduced-motion setting (%s)", (matches) => {
  const media = window.matchMedia("all");
  vi.spyOn(window, "matchMedia").mockImplementation((query) => ({
    ...media, matches: matches && query === "(prefers-reduced-motion: reduce)",
  }));
  expect(prefersReducedMotion()).toBe(matches);
});

// BUG: unregistering a duplicate registration removes the first target.
it.fails("keeps the original target available until its own registration is removed", () => {
  const target = { ...thisComputer, id: "other-computer" };
  const remove = addProjectTargets.register(target);
  try {
    const removeDuplicate = addProjectTargets.register({ ...target });
    removeDuplicate();
    expect(addProjectTargets.get(target.id)).toBe(target);
  } finally {
    remove();
  }
});
