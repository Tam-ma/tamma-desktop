import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { announcer, VERBOSITIES } from "../../a11y/announcer.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import { addProjectDialog } from "../../shell/new-project.svelte";
import { reversible } from "../../reversible/actions.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import CommandPalette from "./CommandPalette.svelte";

beforeEach(() => {
  localStorage.clear();
  ui.load();
  ui.zen = false;
  ui.view = "orc";
  ui.paletteOpen = true;
  daemon.state = initialDaemonState();
  i18n.setExperimental(["browser", "simulator", "arabic"]);
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); ui.paletteOpen = false; i18n.setExperimental([]); });

async function choose(id: string) {
  ui.openPalette();
  await fireEvent.click(await screen.findByTestId("palette-item-" + id));
  expect(ui.paletteOpen).toBe(false);
}

it.each(["tasks", "inbox", "lineage", "welcome"] as const)("opens the %s destination", async view => {
  render(CommandPalette);
  await choose(view);
  expect(ui.view).toBe(view);
  await choose("orc");
  expect(ui.view).toBe("orc");
});

it.each([["dock-terminal", "terminal"], ["dock-tree", "tree"]])("opens %s from Settings with a collapsed dock", async (command, panel) => {
  ui.showSettings("updates");
  ui.setDockMode("collapsed");
  render(CommandPalette);
  await choose(command);
  expect([ui.view, ui.dockPanel, ui.showDock]).toEqual(["orc", panel, true]);
});

it("routes layout actions through the same visible panes used by the app", async () => {
  ui.leftOpen = true;
  ui.rightOpen = true;
  ui.dockMode = "open";
  render(CommandPalette);
  await choose("left");
  expect(ui.showLeft).toBe(false);
  await choose("right");
  expect(ui.showRight).toBe(false);
  await choose("dock");
  expect(ui.showDock).toBe(false);
  await choose("zen");
  expect(ui.zen).toBe(true);
  ui.setShowDiffPrTab(true);
  for (const [action, tab] of [["overview", "overview"], ["lawh", "lawh"], ["diff", "diff"], ["browser", "browser"], ["sim", "simulator"]] as const) {
    await choose(action);
    expect([ui.rightTab, ui.showRight, ui.zen]).toEqual([tab, true, false]);
  }
});

it("opens each usage surface, settings destination and action history", async () => {
  ui.usageCard = false;
  ui.dialOpen = false;
  reversible.historyOpen = false;
  render(CommandPalette);
  await choose("providers");
  expect([ui.view, ui.usageTab]).toEqual(["providers", "usage"]);
  await choose("limits");
  expect([ui.view, ui.usageTab]).toEqual(["providers", "limits"]);
  await choose("usage-card");
  expect(ui.usageCard).toBe(true);
  await choose("pair-phone");
  expect([ui.view, ui.settingsSection, ui.settingsPage]).toEqual(["preferences", "devices", "devices"]);
  await choose("dial");
  expect(ui.dialOpen).toBe(true);
  await choose("history");
  expect(reversible.historyOpen).toBe(true);
});

it("applies theme, language and verbosity commands to their respective consumers", async () => {
  render(CommandPalette);
  for (const theme of ["dark", "light", "high-contrast", "system"] as const) {
    await choose("theme-" + theme);
    expect(ui.theme).toBe(theme);
    expect(document.documentElement.dataset["theme"]).toBe(theme === "system" ? undefined : theme);
  }
  for (const v of VERBOSITIES) {
    await choose("verbosity-" + v);
    expect(announcer.verbosity).toBe(v);
  }
  await choose("lang-ar");
  expect(document.documentElement.dir).toBe("rtl");
  await choose("lang-en");
  expect(document.documentElement.dir).toBe("ltr");
});

it("switches between the selected project, its task, and the projectless chat", async () => {
  const project = { id: "example", name: "Example", branch: null, currentTask: "", pendingDecisions: 0, completed: false,
    registered: true, scratch: false, pr: null, status: "idle", activeSubThreads: 0 } as const;
  daemon.state.projects = [project, { ...project, id: "scratch", name: "Scratch", scratch: true }];
  daemon.state.threads["example"] = [{ kind: "divider", id: "task-row", taskId: "task", label: "Release", at: 1 }];
  render(CommandPalette);
  await choose("proj-example");
  expect(daemon.activeProject?.name).toBe("Example");
  await choose("activity");
  expect(ui.view).toBe("activity");
  await choose("task-task-row");
  expect(ui.jumpTarget).toBe("task-row");
  await choose("no-project");
  expect([daemon.state.activeProjectId, ui.view]).toEqual(["scratch", "orc"]);
});

it("opens the corresponding project form and restores the chosen Settings page", async () => {
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  render(CommandPalette);
  for (const [command, option] of [["add-project", "folder"], ["new-project", "new"], ["clone-project", "url"]] as const) {
    await choose(command);
    expect([addProjectDialog.open, addProjectDialog.option]).toEqual([true, option]);
    addProjectDialog.open = false;
  }
  await choose("settings-appearance-window");
  expect([ui.view, ui.settingsPage]).toEqual(["preferences", "window"]);
  await choose("open");
  expect(ui.view).toBe("orc");
  ui.setTheme("light");
  await choose("theme");
  expect(document.documentElement.dataset["theme"]).toBe("dark");
});

it("finds a Settings page by search keywords and opens the tutorial from the palette", async () => {
  vi.spyOn(daemon, "call").mockResolvedValue({});
  render(CommandPalette);
  const search = screen.getByPlaceholderText("Type a command, project or setting…");
  await fireEvent.input(search, { target: { value: "background" } });
  expect(await screen.findByTestId("palette-item-settings-appearance-window")).toBeVisible();
  await fireEvent.input(search, { target: { value: "" } });
  await choose("tutorial");
  expect(ui.view).toBe("tutorial");
});

it("queries cross-provider context history from the command palette", async () => {
  daemon.connection.phase = "connected";
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  const callSpy = vi.spyOn(daemon, "call").mockImplementation(async (op) => {
    if (op.op === "context_search") {
      return {
        hits: [
          {
            project_id: "p1",
            context_ref: "ctx:p1:0:1",
            thread_key: "t:sub-9",
            provider_instance_id: "codex-work",
            model: "gpt-5.4",
            snippet: "Switched provider after rate limit while implementing FTS5 search",
          },
        ],
      };
    }
    return {};
  });
  render(CommandPalette);
  const search = screen.getByPlaceholderText("Type a command, project or setting…");
  await fireEvent.input(search, { target: { value: "FTS5 search" } });
  const item = await screen.findByTestId("palette-item-ctx-ctx:p1:0:1");
  expect(item).toBeVisible();
  expect(item.textContent).toContain("codex-work/gpt-5.4");
  expect(callSpy).toHaveBeenCalledWith(
    expect.objectContaining({ op: "context_search", query: "FTS5 search" }),
  );
  await fireEvent.click(item);
  expect(ui.view).toBe("activity");
});
