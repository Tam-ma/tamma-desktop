/**
 * In-app title bar (docs/design/DESKTOP-VISUAL-SYSTEM.md §6): Windows / Linux
 * window buttons, the macOS traffic-light inset, drag regions, and the rule
 * that Close raises a close request and never destroys the window.
 */
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { nativeWindowController, platformFromUserAgent, windowChrome, type ChromePlatform, type WindowController } from "../../shell/window-chrome.svelte";
import { i18n } from "../../i18n/i18n.svelte";
import { ui } from "../../stores/ui.svelte";
import WindowControls from "../shell/WindowControls.svelte";

const tauriWindow = vi.hoisted(() => ({
  minimize: vi.fn(async () => {}),
  toggleMaximize: vi.fn(async () => {}),
  close: vi.fn(async () => {}),
  destroy: vi.fn(async () => {}),
  isMaximized: vi.fn(async () => false),
  isFullscreen: vi.fn(async () => false),
}));
const tauriCore = vi.hoisted(() => ({ isTauri: vi.fn(() => false), invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => tauriWindow }));
vi.mock("@tauri-apps/api/core", async (original) => ({ ...(await original<typeof import("@tauri-apps/api/core")>()), isTauri: tauriCore.isTauri, invoke: tauriCore.invoke }));

function fakeWindow(platform: ChromePlatform, initial: { maximized?: boolean; fullscreen?: boolean } = {}) {
  const state = { maximized: initial.maximized ?? false, fullscreen: initial.fullscreen ?? false };
  const controller = {
    platform,
    minimize: vi.fn(async () => {}),
    toggleMaximize: vi.fn(async () => {
      state.maximized = !state.maximized;
    }),
    close: vi.fn(async () => {}),
    isMaximized: vi.fn(async () => state.maximized),
    isFullscreen: vi.fn(async () => state.fullscreen),
  } satisfies WindowController;
  return { controller, state };
}

let detach: (() => void) | null = null;
function attach(controller: WindowController): void {
  detach = windowChrome.attach(controller);
}

beforeEach(() => {
  localStorage.clear();
  ui.load();
  ui.zen = false;
  ui.notice = null;
  vi.clearAllMocks();
  tauriCore.isTauri.mockReturnValue(false);
});
afterEach(() => {
  cleanup();
  detach?.();
  detach = null;
});

describe("window buttons (Windows / Linux)", () => {
  it.each(["windows", "linux"] as const)("%s shows labelled, keyboard-reachable minimize / maximize / close buttons", async (platform) => {
    attach(fakeWindow(platform).controller);
    render(WindowControls);
    const group = await screen.findByRole("group", { name: "Window" });
    const buttons = within(group).getAllByRole("button");
    expect(buttons.map((b) => b.getAttribute("aria-label"))).toEqual(["Minimize", "Maximize", "Close"]);
    for (const b of buttons) {
      expect(b.tagName).toBe("BUTTON");
      expect(b).not.toHaveAttribute("tabindex", "-1");
      expect(b).not.toHaveAttribute("data-tauri-drag-region");
    }
    await userEvent.tab();
    expect(buttons[0]).toHaveFocus();
    await userEvent.tab();
    await userEvent.tab();
    expect(buttons[2]).toHaveFocus();
  });

  it("Close asks the window to close exactly once and does nothing else", async () => {
    const { controller } = fakeWindow("windows");
    attach(controller);
    render(WindowControls);
    await userEvent.click(await screen.findByRole("button", { name: "Close" }));
    expect(controller.close).toHaveBeenCalledTimes(1);
    expect(controller.minimize).not.toHaveBeenCalled();
    expect(controller.toggleMaximize).not.toHaveBeenCalled();
  });

  it("Close also works from the keyboard", async () => {
    const { controller } = fakeWindow("windows");
    attach(controller);
    render(WindowControls);
    (await screen.findByRole("button", { name: "Close" })).focus();
    await userEvent.keyboard("{Enter}");
    expect(controller.close).toHaveBeenCalledTimes(1);
  });

  it("Minimize minimizes", async () => {
    const { controller } = fakeWindow("windows");
    attach(controller);
    render(WindowControls);
    await userEvent.click(await screen.findByRole("button", { name: "Minimize" }));
    expect(controller.minimize).toHaveBeenCalledTimes(1);
    expect(controller.close).not.toHaveBeenCalled();
  });

  it("the middle button switches between Maximize and Restore with the matching glyph", async () => {
    const { controller } = fakeWindow("windows");
    attach(controller);
    render(WindowControls);
    const max = await screen.findByTestId("window-maximize");
    expect(max).toHaveAccessibleName("Maximize");
    expect(max.querySelector("svg")).toHaveAttribute("data-glyph", "maximize");

    await userEvent.click(max);
    expect(controller.toggleMaximize).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(screen.getByTestId("window-maximize")).toHaveAccessibleName("Restore"));
    expect(screen.getByTestId("window-maximize").querySelector("svg")).toHaveAttribute("data-glyph", "restore");

    await userEvent.click(screen.getByTestId("window-maximize"));
    await waitFor(() => expect(screen.getByTestId("window-maximize")).toHaveAccessibleName("Maximize"));
  });

  it("starts as Restore when the window is already maximized", async () => {
    attach(fakeWindow("windows", { maximized: true }).controller);
    render(WindowControls);
    await waitFor(() => expect(screen.getByTestId("window-maximize")).toHaveAccessibleName("Restore"));
  });

  it("follows maximize / restore done outside the buttons (snap, double-click, keyboard)", async () => {
    const { controller, state } = fakeWindow("windows");
    attach(controller);
    render(WindowControls);
    await screen.findByRole("button", { name: "Maximize" });
    state.maximized = true;
    fireEvent(window, new Event("resize"));
    await waitFor(() => expect(screen.getByTestId("window-maximize")).toHaveAccessibleName("Restore"));
  });

  it("reports a failed window action instead of failing silently", async () => {
    const { controller } = fakeWindow("windows");
    controller.close.mockRejectedValueOnce(new Error("window.close not allowed"));
    attach(controller);
    render(WindowControls);
    await userEvent.click(await screen.findByRole("button", { name: "Close" }));
    await waitFor(() => expect(ui.notice).toEqual({ level: "error", message: "window.close not allowed" }));
  });

  it("stops listening for resizes once detached", async () => {
    const { controller } = fakeWindow("windows");
    attach(controller);
    await waitFor(() => expect(controller.isMaximized).toHaveBeenCalledTimes(1));
    detach?.();
    detach = null;
    fireEvent(window, new Event("resize"));
    await Promise.resolve();
    expect(controller.isMaximized).toHaveBeenCalledTimes(1);
    expect(windowChrome.platform).toBe("browser");
  });
});

describe("no custom buttons where the OS or browser provides them", () => {
  it.each(["macos", "browser"] as const)("%s renders no window buttons", async (platform) => {
    attach(fakeWindow(platform).controller);
    render(WindowControls);
    await Promise.resolve();
    expect(screen.queryByTestId("window-controls")).toBeNull();
    expect(screen.queryByRole("button", { name: "Close" })).toBeNull();
  });
});

describe("title bar inside the app shell", () => {
  async function renderShell(controller: WindowController) {
    render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0 }), chrome: controller } });
    await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
  }

  it("Windows: one bar holds the thread title, the panel toggles and the window buttons", async () => {
    const { controller } = fakeWindow("windows");
    await renderShell(controller);
    expect(screen.getAllByTestId("title-bar")).toHaveLength(1);
    const bar = screen.getByTestId("title-bar");
    expect(bar).toHaveAttribute("data-platform", "windows");
    expect(within(bar).getByTestId("branch-pill")).toBeInTheDocument();
    expect(within(bar).getByTestId("theme-toggle")).toBeInTheDocument();
    expect(within(bar).getByRole("button", { name: "Close" })).toBeInTheDocument();
    // The buttons are the last thing in the bar, so they sit in the window's top corner.
    expect(bar.lastElementChild).toBe(screen.getByTestId("window-controls"));
    expect(screen.queryByTestId("traffic-light-inset")).toBeNull();

    await userEvent.click(within(bar).getByRole("button", { name: "Close" }));
    expect(controller.close).toHaveBeenCalledTimes(1);
  });

  it("the bar and the sidebar header are drag regions; controls inside them are not", async () => {
    await renderShell(fakeWindow("windows").controller);
    const bar = screen.getByTestId("title-bar");
    const header = screen.getByTestId("sidebar-header");
    expect(bar).toHaveAttribute("data-tauri-drag-region");
    expect(header).toHaveAttribute("data-tauri-drag-region");
    // Free space to grab exists in both halves of the row.
    expect(bar.querySelector("span[data-tauri-drag-region].flex-1")).not.toBeNull();
    expect(header.querySelector("span[data-tauri-drag-region].flex-1")).not.toBeNull();
    for (const el of [...bar.querySelectorAll("button"), ...header.querySelectorAll("button")]) {
      expect(el, el.getAttribute("aria-label") ?? el.textContent ?? "").not.toHaveAttribute("data-tauri-drag-region");
    }
  });

  it("the sidebar toggle lives in the sidebar header, and moves into the bar when the sidebar is hidden", async () => {
    await renderShell(fakeWindow("windows").controller);
    const inHeader = within(screen.getByTestId("sidebar-header")).getByRole("button", { name: /Toggle left navigation/ });
    expect(within(screen.getByTestId("title-bar")).queryByRole("button", { name: /Toggle left navigation/ })).toBeNull();
    await userEvent.click(inHeader);
    await waitFor(() => expect(screen.queryByTestId("left-nav")).toBeNull());
    const inBar = within(screen.getByTestId("title-bar")).getByRole("button", { name: /Toggle left navigation/ });
    await userEvent.click(inBar);
    await waitFor(() => expect(screen.getByTestId("left-nav")).toBeInTheDocument());
  });

  it("macOS: the traffic lights get an inset in the sidebar header, or in the bar when the sidebar is hidden", async () => {
    await renderShell(fakeWindow("macos").controller);
    expect(screen.queryByTestId("window-controls")).toBeNull();
    const header = screen.getByTestId("sidebar-header");
    expect(within(header).getByTestId("traffic-light-inset")).toBeInTheDocument();
    expect(within(screen.getByTestId("title-bar")).queryByTestId("traffic-light-inset")).toBeNull();

    await userEvent.click(within(header).getByRole("button", { name: /Toggle left navigation/ }));
    await waitFor(() => expect(screen.queryByTestId("left-nav")).toBeNull());
    const bar = screen.getByTestId("title-bar");
    expect(within(bar).getByTestId("traffic-light-inset")).toBeInTheDocument();
    // The inset comes first, so nothing sits under the traffic lights.
    expect(bar.firstElementChild).toBe(within(bar).getByTestId("traffic-light-inset"));
  });

  it("macOS in a right-to-left language: the inset moves to the bar's end, the physical top-left", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    try {
      await renderShell(fakeWindow("macos").controller);
      expect(within(screen.getByTestId("sidebar-header")).queryByTestId("traffic-light-inset")).toBeNull();
      const bar = screen.getByTestId("title-bar");
      const inset = within(bar).getByTestId("traffic-light-inset");
      // Last in a right-to-left row is the left edge, where the traffic lights are.
      expect(bar.lastElementChild).toBe(inset);
      expect(screen.getAllByTestId("traffic-light-inset")).toHaveLength(1);
    } finally {
      i18n.setExperimental([]);
      i18n.setLocale("en");
    }
  });

  it("macOS full screen has no traffic lights, so no inset", async () => {
    await renderShell(fakeWindow("macos", { fullscreen: true }).controller);
    await waitFor(() => expect(windowChrome.fullscreen).toBe(true));
    expect(screen.queryByTestId("traffic-light-inset")).toBeNull();
  });

  it("a plain browser gets neither window buttons nor an inset", async () => {
    render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0 }) } });
    await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
    expect(screen.getByTestId("title-bar")).toHaveAttribute("data-platform", "browser");
    expect(screen.queryByTestId("window-controls")).toBeNull();
    expect(screen.queryByTestId("traffic-light-inset")).toBeNull();
  });
});

describe("native window controller", () => {
  it("is inert outside the native shell", async () => {
    const controller = nativeWindowController("Mozilla/5.0 (Windows NT 10.0; Win64; x64)");
    expect(controller.platform).toBe("browser");
    await controller.close();
    expect(tauriWindow.close).not.toHaveBeenCalled();
  });

  it("closes through getCurrentWindow().close() and never destroys the window", async () => {
    tauriCore.isTauri.mockReturnValue(true);
    const controller = nativeWindowController("Mozilla/5.0 (Windows NT 10.0; Win64; x64)");
    expect(controller.platform).toBe("windows");
    await controller.close();
    expect(tauriWindow.close).toHaveBeenCalledTimes(1);
    expect(tauriWindow.destroy).not.toHaveBeenCalled();

    await controller.minimize();
    await controller.toggleMaximize();
    expect(await controller.isMaximized()).toBe(false);
    expect(tauriWindow.minimize).toHaveBeenCalledTimes(1);
    expect(tauriWindow.toggleMaximize).toHaveBeenCalledTimes(1);
    expect(tauriWindow.destroy).not.toHaveBeenCalled();
  });

  it("names the native traffic lights on macOS only", async () => {
    tauriCore.isTauri.mockReturnValue(true);
    const labels = { close: "Close", minimize: "Minimize", zoom: "Zoom" };
    const mac = nativeWindowController("Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)");
    expect(mac.platform).toBe("macos");
    await mac.labelButtons?.(labels);
    expect(tauriCore.invoke).toHaveBeenCalledWith("label_window_buttons", { labels });
    // Windows / Linux draw their own named buttons; nothing to send.
    expect(nativeWindowController("Mozilla/5.0 (Windows NT 10.0; Win64; x64)").labelButtons).toBeUndefined();
  });

  it("maps the user agent to a title-bar treatment", () => {
    expect(platformFromUserAgent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")).toBe("windows");
    expect(platformFromUserAgent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15")).toBe("macos");
    expect(platformFromUserAgent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15")).toBe("linux");
  });

  it("the title-bar sources never call destroy, exit or the quit command", () => {
    for (const file of ["src/lib/shell/window-chrome.svelte.ts", "src/lib/components/shell/WindowControls.svelte", "src/lib/components/shell/TitleBar.svelte"]) {
      const source = readFileSync(resolve(process.cwd(), file), "utf8").replace(/\/\*[\s\S]*?\*\/|<!--[\s\S]*?-->|\/\/.*$/gm, "");
      expect(source, file).not.toMatch(/\.destroy\s*\(|\bexit\s*\(|quit_ui|process\.exit/);
    }
  });
});
