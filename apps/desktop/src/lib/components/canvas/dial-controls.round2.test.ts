import { tutorial } from "../../stores/tutorial.svelte";
import { parseTutorialStatus } from "../../tutorial/model";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import AutonomyDial from "./AutonomyDial.svelte";

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.autonomy = 40;
  ui.dialOpen = true;
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  ui.dialOpen = false;
  ui.closeView();
});

it("shows each history surface, then opens the autonomy settings page", async () => {
  daemon.state.policyHistory = ["status-bar", "welcome", "settings", "unknown"].map((surface, i) => ({
    id: "entry-" + i,
    at: i,
    old: i === 0 ? null : i,
    new: i + 1,
    surface,
    actor: "operator",
  }));
  render(AutonomyDial);
  await fireEvent.click(await screen.findByTestId("dial-history-toggle"));
  const history = screen.getByTestId("dial-history");
  for (const label of ["status bar", "welcome", "settings", "desktop"])
    expect(history).toHaveTextContent(label + " · operator");
  expect(history).toHaveTextContent("— → 1");
  await fireEvent.click(screen.getByTestId("dial-open-settings"));
  expect(ui.dialOpen).toBe(false);
  expect(ui.settingsSection).toBe("automation");
  expect(ui.settingsPage).toBe("autonomy");
});
it("commits only valid changes, reports a refused write and leaves the committed level visible", async () => {
  const commit = vi.spyOn(daemon, "setAutonomy").mockRejectedValue("policy unavailable");
  render(AutonomyDial);
  const typed = await screen.findByTestId("dial-typed");
  const apply = screen.getByTestId("dial-typed-apply");
  await fireEvent.focus(typed);
  for (const input of ["invalid", "-1", "101"]) {
    await fireEvent.input(typed, { target: { value: input } });
    await fireEvent.click(apply);
    expect(screen.getByRole("alert")).toHaveTextContent(/0.*100/);
  }
  await fireEvent.input(typed, { target: { value: "40" } });
  await fireEvent.click(apply);
  expect(commit).not.toHaveBeenCalled();
  await fireEvent.keyDown(screen.getByRole("slider"), { key: "ArrowRight", shiftKey: true });
  expect(commit).toHaveBeenCalledWith(45, "status-bar");
  expect(await screen.findByRole("alert")).toHaveTextContent("policy unavailable");
  expect(screen.getByTestId("dial-trigger")).toHaveTextContent("40");
});

it("opens the tutorial from the paused settings dial and closes the popover", async () => {
  tutorial.status = parseTutorialStatus({ completed: false, automation_paused: true });
  vi.spyOn(daemon, "call").mockResolvedValue({});
  ui.dialOpen = false;
  try {
    render(AutonomyDial, { surface: "settings" });
    const trigger = screen.getByTestId("settings-dial-trigger");
    await fireEvent.click(trigger);
    expect(await screen.findByTestId("dial-tutorial-paused")).toBeVisible();
    await fireEvent.click(screen.getByTestId("dial-open-tutorial"));
    expect(ui.view).toBe("tutorial");
    expect(trigger).toHaveAttribute("aria-expanded", "false");
  } finally {
    tutorial.status = null;
  }
});

it("shows an empty history and commits a plain arrow adjustment through the slider", async () => {
  daemon.state.policyHistory = [];
  const commit = vi.spyOn(daemon, "setAutonomy").mockResolvedValue(41);
  render(AutonomyDial);
  await fireEvent.click(await screen.findByTestId("dial-history-toggle"));
  expect(screen.getByTestId("dial-history")).toHaveTextContent("No changes recorded yet.");
  const slider = screen.getByRole("slider");
  slider.focus();
  await fireEvent.keyDown(slider, { key: "ArrowRight" });
  await fireEvent.keyUp(slider, { key: "ArrowRight" });
  expect(commit).toHaveBeenCalledWith(41, "status-bar");
});
