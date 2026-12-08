import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { ui } from "../../stores/ui.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import ProvidersDashboard from "./ProvidersDashboard.svelte";
import AgentsMessagingSection from "./AgentsMessagingSection.svelte";
import GlobalView from "./GlobalView.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  ui.closeView();
});
it("takes the dashboard's switching shortcut directly to the provider fallback settings", async () => {
  Object.assign(daemon.state, initialDaemonState());
  render(ProvidersDashboard);
  await fireEvent.click(screen.getByRole("button", { name: "What happens when one runs out" }));
  expect(ui.settingsSection).toBe("ai-accounts");
  expect(ui.settingsPage).toBe("fallback");
});
it("returns to chat on Escape inside the view and keeps unrelated outside key events local", async () => {
  ui.openView("tasks");
  render(GlobalView);
  const settings = screen.getByTestId("back-to-chat");
  const outside = document.createElement("button");
  document.body.appendChild(outside);
  try {
    await fireEvent.keyDown(outside, { key: "Escape" });
    expect(ui.view).toBe("tasks");
    await fireEvent.keyDown(settings, { key: "Escape" });
    expect(ui.view).toBe("orc");
  } finally {
    outside.remove();
  }
});
it("retains the messaging setting and reports a rejected change after its initial read fails", async () => {
  Object.assign(daemon.state, initialDaemonState());
  vi.spyOn(daemon, "loadAgentMessagingSettings").mockRejectedValue(new Error("offline"));
  const write = vi.spyOn(daemon, "setAgentMessaging").mockRejectedValue("Change refused");
  render(AgentsMessagingSection);
  const control = screen.getByTestId("agents-messaging-cross-project");
  await fireEvent.click(control);
  expect(write).toHaveBeenCalledWith("cross_project", true);
  expect(screen.getByRole("alert")).toHaveTextContent("Change refused");
  expect(control).toHaveAttribute("aria-checked", "false");
});

it.each([
  ["keybindings", "keybindings-editor"],
  ["welcome", "welcome"],
  ["tutorial", "automation-tutorial"],
  ["lineage", "lineage-view"],
  ["inbox", "reading-room"],
  ["activity", "activity-view"],
] as const)("renders the saved %s view and returns to the thread using its back button", async (view, testId) => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = "idle";
  vi.spyOn(daemon, "request").mockResolvedValue({});
  if (view === "activity") {
    daemon.state.activeProjectId = "repo";
    daemon.state.projects = [
      {
        id: "repo",
        name: "Repo",
        scratch: false,
        branch: null,
        pr: null,
        status: "idle",
        currentTask: "",
        activeSubThreads: 0,
        pendingDecisions: 0,
        completed: false,
      },
    ];
  }
  ui.view = view;
  render(GlobalView);
  expect(screen.getByTestId(testId)).toBeVisible();
  await fireEvent.click(screen.getByTestId("back-to-chat"));
  expect(ui.view).toBe("orc");
});

it("opens the connectors settings from a restored connectors shortcut", async () => {
  ui.view = "connectors";
  render(GlobalView);
  await fireEvent.click(screen.getByTestId("open-connectors-settings"));
  expect(ui.view).toBe("preferences");
  expect(ui.settingsSection).toBe("connectors");
});
