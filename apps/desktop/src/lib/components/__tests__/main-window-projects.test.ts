import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { tick } from "svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import { addProjectDialog } from "../../shell/new-project.svelte";
import type { EventSink } from "../../ipc/transport";

let deliver: EventSink;

beforeEach(async ({ task }) => {
  const mac = task.name.includes("macOS");
  // jsdom has no layout. Give Floating UI a rendered anchor rectangle.
  const rect = new DOMRect(8, 8, 96, 24);
  vi.spyOn(Element.prototype, "getClientRects").mockReturnValue(Object.assign([rect], {
    item: (index: number) => index === 0 ? rect : null,
  }));
  localStorage.clear();
  addProjectDialog.open = false;
  ui.load();
  ui.closeView();
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue(mac ? "Macintosh" : "Windows");
  const transport = new DemoTransport();
  const subscribe = transport.subscribe.bind(transport);
  vi.spyOn(transport, "subscribe").mockImplementation(sink => {
    deliver = sink;
    return subscribe(sink);
  });
  render(App, { props: { transport, chrome: {
    platform: mac ? "macos" : "windows", minimize: async () => {}, toggleMaximize: async () => {}, close: async () => {},
    isMaximized: async () => false, isFullscreen: async () => false,
  } } });
  await screen.findByTestId("orc-stream");
  daemon.state.live = { state: "connected", daemon: null, reason: null };
  if (!task.name.includes("shortcut")) {
    daemon.state.projects = [];
    daemon.state.activeProjectId = null;
  } else {
    expect(daemon.activeProject?.id).toBeTruthy();
  }
  vi.spyOn(daemon, "call").mockResolvedValue({ project_id: "picked", name: "Picked" });
  await tick();
});

afterEach(() => { cleanup(); vi.restoreAllMocks(); addProjectDialog.open = false; });

/** The sidebar and the palette open the Add project dialog; its Local folder option picks a folder. */
async function pickInDialog() {
  const dialog = await screen.findByTestId("add-project-dialog");
  expect(within(dialog).getByTestId("add-project-tab-folder")).toHaveAttribute("aria-pressed", "true");
  await userEvent.click(within(dialog).getByRole("button", {name: "Add a project folder"}));
}

it.each(["title", "sidebar plus", "sidebar empty", "empty chat", "welcome", "shortcut", "palette", "File", "drop", "macOS shortcut", "macOS menu"])("adds and selects through %s", async (entry) => {
  const button = (name: string) => screen.getByRole("button", { name });
  switch (entry) {
    case "title":
      await userEvent.click(button("No project"));
      await userEvent.click(await screen.findByRole("menuitem", {name: "Add project…"}));
      await pickInDialog();
      break;
    case "sidebar plus": await userEvent.click(button("Add project…")); await pickInDialog(); break;
    case "sidebar empty": await userEvent.click(button("Add project")); await pickInDialog(); break;
    case "empty chat":
    case "welcome":
      if (entry === "welcome") {
        ui.openView("welcome");
        await screen.findByTestId("welcome");
      }
      await userEvent.click(await screen.findByRole("button", {name: "Add a project folder"}));
      break;
    // The menu, the shortcut and the native menu open the Add project options on Local folder.
    case "macOS shortcut": await fireEvent.keyDown(window, {key:"o", metaKey:true}); await pickInDialog(); break;
    case "shortcut": await fireEvent.keyDown(window, {key:"o", ctrlKey:true}); await pickInDialog(); break;
    case "palette":
      ui.openPalette();
      await userEvent.click(await screen.findByRole("option", {name:/Add project…/}));
      await pickInDialog();
      break;
    case "File":
      await fireEvent.keyDown(window, {key:"f", altKey:true});
      await userEvent.click(await screen.findByRole("menuitem", {name:/Add project…/i}));
      await pickInDialog();
      break;
    case "drop": deliver({kind:"shell.project_drop", tokens:["native-token"]}); break;
    case "macOS menu": deliver({kind:"shell.menu", action:"add_project"}); await pickInDialog(); break;
  }
  await waitFor(() => expect(daemon.call).toHaveBeenCalledWith(entry === "drop"
    ? {op:"project_add", drop_token:"native-token"} : {op:"project_add"}));
  expect(daemon.activeProject?.id).toBe("picked");
  // The dialog closes once the project is added.
  await waitFor(() => expect(screen.queryByTestId("add-project-dialog")).toBeNull());
});

it.each([["New project…", "new"], ["Clone a Git repository…", "url"]])("the palette's %s opens the Add project dialog on that option", async (label, option) => {
  ui.openPalette();
  await userEvent.click(await screen.findByRole("option", {name: new RegExp(label)}));
  const dialog = await screen.findByTestId("add-project-dialog");
  expect(within(dialog).getByTestId(`add-project-tab-${option}`)).toHaveAttribute("aria-pressed", "true");
  expect(daemon.call).not.toHaveBeenCalledWith({op: "project_add"});
});

it.each([["nav-new-project"], ["nav-new-first-project"]])("the sidebar's %s opens the Add project dialog on New project", async (testId) => {
  await userEvent.click(screen.getByTestId(testId));
  const dialog = await screen.findByTestId("add-project-dialog");
  expect(within(dialog).getByTestId("add-project-tab-new")).toHaveAttribute("aria-pressed", "true");
  expect(within(dialog).getByTestId("add-project-new-name")).toBeInTheDocument();
});

it("opens Settings and requests Quit from the File menu and shortcuts", async () => {
  const quit = vi.spyOn(daemon, "request").mockResolvedValue(undefined);
  const file = screen.getByRole("button", { name:"File" });
  await userEvent.click(file);
  const menu = within(await screen.findByRole("menu"));
  await userEvent.click(menu.getByRole("menuitem", {name:/Settings/}));
  expect(ui.settingsOpen).toBe(true);
  ui.closeView();
  await fireEvent.keyDown(window, {key:",", ctrlKey:true});
  expect(ui.settingsOpen).toBe(true);
  await userEvent.click(file);
  await userEvent.click(await screen.findByRole("menuitem", {name:/Quit/}));
  await fireEvent.keyDown(window, {key:"q", ctrlKey:true});
  expect(quit.mock.calls.filter(([command]) => command === "quit_ui")).toHaveLength(2);
});

it("moves between File commands with arrows and restores focus on Escape", async () => {
  const file = screen.getByRole("button", { name: "File" });
  file.focus();
  await userEvent.keyboard("{Alt>}f{/Alt}");
  const add = await screen.findByRole("menuitem", { name: /Add project…/ });
  if (document.activeElement !== add) await userEvent.keyboard("{ArrowDown}");
  expect(add).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}");
  expect(screen.getByRole("menuitem", { name: /Settings/ })).toHaveFocus();
  await userEvent.keyboard("{Escape}");
  await waitFor(() => expect(file).toHaveFocus());
  await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
});

it("honors rebound File commands and already-handled key events", async () => {
  try {
    expect(ui.setBinding("openFileMenu", "Alt+M")).toEqual({ok: true});
    expect(ui.setBinding("openPalette", "Alt+F")).toEqual({ok: true});
    await fireEvent.keyDown(window, {key: "f", altKey: true});
    expect(ui.paletteOpen).toBe(true);
    expect(ui.fileMenuOpen).toBe(false);
    ui.paletteOpen = false;

    const handled = new KeyboardEvent("keydown", {key: "m", altKey: true, cancelable: true});
    handled.preventDefault();
    await fireEvent(window, handled);
    expect(ui.fileMenuOpen).toBe(false);
    await fireEvent.keyDown(window, {key: "m", altKey: true});
    expect(ui.fileMenuOpen).toBe(true);
    ui.fileMenuOpen = false;

    expect(ui.setBinding("addProject", "Mod+P")).toEqual({ok: true});
    expect(ui.setBinding("openPalette", "Mod+O")).toEqual({ok: true});
    await fireEvent.keyDown(window, {key: "خ", code: "KeyO", ctrlKey: true});
    expect(ui.paletteOpen).toBe(true);
    expect(daemon.call).not.toHaveBeenCalledWith({op: "project_add"});
    ui.paletteOpen = false;
    await fireEvent.keyDown(window, {key: "p", ctrlKey: true});
    expect(addProjectDialog.open).toBe(true);
    expect(addProjectDialog.option).toBe("folder");
  } finally {
    ui.resetBindings();
    ui.paletteOpen = false;
    ui.fileMenuOpen = false;
  }
});

it("keeps File closed on key repeat and while a dialog owns the window", async () => {
  await fireEvent.keyDown(window, {key: "f", altKey: true, repeat: true});
  expect(ui.fileMenuOpen).toBe(false);
  for (const role of ["dialog", "alertdialog"]) {
    const modal = document.createElement("div");
    modal.setAttribute("role", role);
    document.body.append(modal);
    try {
      await fireEvent.keyDown(modal, {key: "f", altKey: true});
      expect(ui.fileMenuOpen).toBe(false);
    } finally {
      modal.remove();
    }
  }
});
