import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { invoke } from "@tauri-apps/api/core";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { thisComputer } from "../../shell/add-project-target.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { updates } from "../../stores/updates.svelte";
import CommandPalette from "./CommandPalette.svelte";
import AddProjectPrompt from "./AddProjectPrompt.svelte";
import WelcomeView from "../welcome/WelcomeView.svelte";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), isTauri: () => false }));
beforeEach(() => {
  daemon.state = initialDaemonState();
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  ui.paletteOpen = true;
  ui.handoff = null;
  ui.notice = null;
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); ui.paletteOpen = false; });

it.each([0, 27, null])("hands the current project to a terminal from the palette using cursor %s", async cursor => {
  const copies: string[] = [];
  vi.stubGlobal("navigator", { userAgent: navigator.userAgent, platform: navigator.platform, clipboard: { writeText: async (cmd: string) => { copies.push(cmd); } } });
  daemon.state.activeProjectId = "doc-project";
  ui.handoff = { workflowId: "doc-project", cursor, tab: "thread", at: 1 };
  render(CommandPalette);
  await fireEvent.click(await screen.findByTestId("palette-item-open-in-terminal"));
  const command = "tamma attach doc-project" + (cursor === null ? "" : " --cursor " + cursor);
  expect(copies).toEqual([command]);
  expect(ui.notice).toMatchObject({ level: "info", message: expect.stringContaining(command) });
  expect(ui.paletteOpen).toBe(false);
});

it("routes the palette's update check to Settings and reads the available release", async () => {
  updates.phase = "idle";
  vi.mocked(invoke).mockResolvedValueOnce({ version: "2.4", notes: "Update notes" });
  render(CommandPalette);
  await fireEvent.click(await screen.findByTestId("palette-item-check-updates"));
  expect(ui.settingsSection).toBe("updates");
  expect(updates.release).toMatchObject({ version: "2.4" });
  expect(updates.phase).toBe("available");
});

it("leaves the empty repository list for project-root settings", async () => {
  vi.spyOn(thisComputer, "projectsRoot").mockResolvedValue({ path: "/fixtures/projects", isDefault: true });
  vi.spyOn(thisComputer, "cloneHosts").mockResolvedValue([{ accountId: "docs", host: "gitlab.com", kind: "gitlab", label: "Docs" }]);
  vi.spyOn(thisComputer, "hostRepos").mockResolvedValue([]);
  const ondone = vi.fn();
  render(AddProjectPrompt, { initial: "host", ondone });
  expect(await screen.findByTestId("add-project-host-empty")).toBeVisible();
  await fireEvent.click(screen.getByTestId("add-project-root-change"));
  expect([ui.settingsSection, ui.settingsPage]).toEqual(["projects", "projects"]);
  expect(ondone).toHaveBeenCalledOnce();
});

it("shows scratch discovery as checking until the connection can confirm whether the workspace exists", async () => {
  daemon.connection.phase = "connecting";
  vi.spyOn(daemon, "request").mockResolvedValue({});
  render(WelcomeView);
  await fireEvent.click(screen.getByTestId("welcome-step-scratch"));
  expect(screen.getByTestId("discovery-scratch")).toHaveAttribute("data-state", "checking");
  daemon.connection.phase = "connected";
  await waitFor(() => expect(screen.getByTestId("discovery-scratch")).toHaveAttribute("data-state", "missing"));
  expect(screen.queryByTestId("promote-scratch")).toBeNull();
});

it("returns focus to the invoking button when Escape dismisses the palette", async () => {
  const trigger = document.createElement("button");
  document.body.append(trigger);
  try {
    ui.paletteOpen = false;
    render(CommandPalette);
    trigger.focus();
    ui.openPalette();
    const input = await screen.findByPlaceholderText("Type a command, project or setting…");
    input.focus();
    await fireEvent.keyDown(input, { key: "Escape", code: "Escape" });
    await waitFor(() => expect(ui.paletteOpen).toBe(false));
    await waitFor(() => expect(trigger).toHaveFocus());
  } finally {
    trigger.remove();
  }
});
