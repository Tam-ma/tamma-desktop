import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { demoSnapshot } from "../../../test/fixtures/demo-data";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import TitleBar from "./TitleBar.svelte";

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  localStorage.clear();
  ui.load();
  ui.closeView();
  ui.zen = false;
  ui.leftOpen = false;
  ui.rightOpen = false;
  ui.dockMode = "collapsed";
});
afterEach(() => {
  cleanup();
  ui.handoff = null;
  ui.notice = null;
  vi.unstubAllGlobals();
});

it("restores the sidebar, opens both panels and hides them together in focus mode", async () => {
  render(TitleBar);
  await fireEvent.click(screen.getByTestId("sidebar-show"));
  expect(ui.showLeft).toBe(true);
  expect(screen.queryByTestId("sidebar-show")).toBeNull();
  await fireEvent.click(screen.getByTestId("toggle-right"));
  await fireEvent.click(screen.getByTestId("toggle-dock"));
  expect([ui.showRight, ui.showDock]).toEqual([true, true]);
  await fireEvent.click(screen.getByTestId("toggle-zen"));
  expect(screen.getByTestId("toggle-zen")).toHaveAttribute("aria-pressed", "true");
  expect([ui.showLeft, ui.showRight, ui.showDock]).toEqual([false, false, false]);
  await fireEvent.click(screen.getByTestId("toggle-zen"));
  expect([ui.showLeft, ui.showRight, ui.showDock]).toEqual([true, true, true]);
  ui.showSettings("appearance", "theme");
  await tick();
  expect(screen.getByTestId("toggle-dock")).toBeDisabled();
});

it.each([null, 0, 12])("copies the selected workflow's terminal command at cursor %s", async cursor => {
  const p = demoSnapshot(0).projects.find(p => !p.scratch)!;
  daemon.state.projects = [p];
  daemon.state.activeProjectId = p.id;
  ui.handoff = { workflowId: p.id, cursor, tab: "thread", at: 1 };
  const writeText = vi.fn().mockResolvedValue(undefined);
  const original = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  try {
    render(TitleBar);
    await fireEvent.click(screen.getByTestId("open-in-terminal"));
    const command = "tamma attach " + p.id + (cursor === null ? "" : " --cursor " + cursor);
    expect(writeText).toHaveBeenCalledWith(command);
    expect(ui.notice?.message).toContain('Copied "' + command + '"');
  } finally {
    if (original) Object.defineProperty(navigator, "clipboard", original);
    else Reflect.deleteProperty(navigator, "clipboard");
  }
});
