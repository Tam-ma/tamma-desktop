import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { tick } from "svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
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

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it.each(["title", "sidebar plus", "sidebar empty", "empty chat", "welcome", "shortcut", "palette", "File", "drop", "macOS shortcut", "macOS menu"])("adds and selects through %s", async (entry) => {
  const button = (name: string) => screen.getByRole("button", { name });
  switch (entry) {
    case "title":
      await userEvent.click(button("No project"));
      await userEvent.click(await screen.findByRole("menuitem", {name: "Add project…"}));
      break;
    case "sidebar plus": await userEvent.click(button("Add project…")); break;
    case "sidebar empty": await userEvent.click(button("Add project")); break;
    case "empty chat":
    case "welcome":
      if (entry === "welcome") {
        ui.openView("welcome");
        await screen.findByTestId("welcome");
      }
      await userEvent.click(await screen.findByRole("button", {name: "Add a project folder"}));
      break;
    case "macOS shortcut": await fireEvent.keyDown(window, {key:"o", metaKey:true}); break;
    case "shortcut": await fireEvent.keyDown(window, {key:"o", ctrlKey:true}); break;
    case "palette":
      ui.openPalette();
      await userEvent.click(await screen.findByRole("option", {name:/Add project…/}));
      break;
    case "File":
      await fireEvent.keyDown(window, {key:"f", altKey:true});
      await userEvent.click(await screen.findByRole("menuitem", {name:/Add project…/i}));
      break;
    case "drop": deliver({kind:"shell.project_drop", tokens:["native-token"]}); break;
    case "macOS menu": deliver({kind:"shell.menu", action:"add_project"}); break;
  }
  await waitFor(() => expect(daemon.call).toHaveBeenCalledWith(entry === "drop"
    ? {op:"project_add", drop_token:"native-token"} : {op:"project_add"}));
  expect(daemon.activeProject?.id).toBe("picked");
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
