import { afterEach, expect, it, vi } from "vitest";
import { tick } from "svelte";
import { isRightTabEnabled, ui, UiStore, prefersReducedMotion } from "../stores/ui.svelte";
import type { RightTab } from "../stores/reducer";
import { openInTerminal } from "./actions";
import { addPathResult, addProject } from "./add-project";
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
  expect((await addPathResult("/workspace/repo")).notice).toEqual(notice);
});

it("preserves a dock split across reload and brings repeated checkpoint requests into view", () => {
  const state = new UiStore(localStorage);
  const before = state.dockSplit;
  state.toggleDockSplit();
  expect(new UiStore(localStorage).dockSplit).toBe(!before);
  state.setShowDiffPrTab(true);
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
  [[], ["overview", "lawh"]],
  [["browser"], ["overview", "lawh", "browser"]],
  [["simulator"], ["overview", "lawh", "simulator"]],
  [["browser", "simulator"], ["overview", "lawh", "browser", "simulator"]],
])("lists only reachable right tabs with flags %j", (flags, tabs) => {
  const all: RightTab[] = ["overview", "lawh", "browser", "simulator", "diff"];
  expect(all.filter((tab) => isRightTabEnabled(tab, flags, false))).toEqual(tabs);
  expect(all.filter((tab) => isRightTabEnabled(tab, flags, true))).toEqual([...tabs, "diff"]);
});

it.each([true, false])("reads the system reduced-motion setting (%s)", (matches) => {
  const media = window.matchMedia("all");
  vi.spyOn(window, "matchMedia").mockImplementation((query) => ({
    ...media, matches: matches && query === "(prefers-reduced-motion: reduce)",
  }));
  expect(prefersReducedMotion()).toBe(matches);
});
