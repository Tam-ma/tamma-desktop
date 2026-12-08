import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { tutorial } from "../../stores/tutorial.svelte";
import { ui } from "../../stores/ui.svelte";
import { parseTutorialStatus } from "../../tutorial/model";
import SettingsView from "./SettingsView.svelte";

beforeEach(() => {
  daemon.state = initialDaemonState();
  ui.openSettings();
  ui.setSettingsSection("automation", "autonomy");
  tutorial.status = null;
  vi.spyOn(daemon, "call").mockResolvedValue({});
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it.each([
  { completed: true, label: "Review the tutorial", mode: "review", status: "Finished." },
  { completed: false, label: "Start the tutorial", mode: "full", status: "Not finished yet" },
])("opens the $mode tutorial from the automation settings after status arrives", async ({ completed, label, mode, status }) => {
  render(SettingsView);
  const button = screen.getByTestId("settings-tutorial-open");
  expect(button).toBeDisabled();
  tutorial.status = parseTutorialStatus({ completed });
  await tick();
  expect(screen.getByTestId("settings-tutorial")).toHaveTextContent(status);
  expect(button).toHaveAccessibleName(label);
  await fireEvent.click(button);
  expect(ui.view).toBe("tutorial");
  expect(tutorial.mode).toBe(mode);
});

it("updates the settings badge as pending device requests are resolved", async () => {
  render(SettingsView);
  expect(screen.queryByTestId("devices-nav-badge")).toBeNull();
  daemon.state.pendingPairings = ["first", "second"].map(requestId => ({
    requestId, deviceId: requestId, label: requestId, platform: "linux", jktPrefix: "", sas: null, expiresAt: null, requestedAt: 0,
  }));
  await tick();
  expect(screen.getByTestId("devices-nav-badge")).toHaveTextContent("2");
  daemon.state.pendingPairings = daemon.state.pendingPairings.slice(1);
  await tick();
  expect(screen.getByTestId("devices-nav-badge")).toHaveTextContent("1");
  daemon.state.pendingPairings = [];
  await tick();
  expect(screen.queryByTestId("devices-nav-badge")).toBeNull();
});

it("links from Tamma AI settings to the provider accounts editor", async () => {
  ui.setSettingsSection("tamma-ai");
  render(SettingsView);
  await fireEvent.click(screen.getByTestId("tamma-ai-providers-link"));
  expect(screen.getByTestId("settings-page-ai-accounts-accounts")).toHaveAttribute("aria-current", "page");
  expect(screen.getByTestId("providers-settings")).toBeVisible();
});

it.each(["altKey", "ctrlKey", "metaKey"])("retains focus when a modified arrow key belongs to the OS (%s)", async modifier => {
  render(SettingsView);
  const agents = screen.getByTestId("settings-nav-automation");
  agents.focus();
  await fireEvent.keyDown(agents, { key: "ArrowDown", [modifier]: true });
  expect(agents).toHaveFocus();
  await fireEvent.keyDown(agents, { key: "End" });
  expect(screen.getByTestId("settings-nav-about")).toHaveFocus();
});
