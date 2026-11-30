/**
 * Window chrome: which title-bar treatment this window gets and the few window
 * actions the in-app title bar performs (docs/design/DESKTOP-VISUAL-SYSTEM.md §6).
 *
 * - Windows / Linux: the OS title bar is off (`decorations: false`), so the app
 *   draws minimize / maximize-restore / close itself.
 * - macOS: native traffic lights sit over the sidebar header; content is inset.
 * - Plain browser (development, tests): no window to control.
 *
 * Close is always a close *request* (`getCurrentWindow().close()`), so the host
 * can ask about running agents first. Nothing here destroys the window or exits.
 */
import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { isMacPlatform } from "../keybindings";

export type ChromePlatform = "windows" | "linux" | "macos" | "browser";

/** The window operations the title bar needs; injectable so tests can observe them. */
export interface WindowController {
  readonly platform: ChromePlatform;
  minimize(): Promise<void>;
  toggleMaximize(): Promise<void>;
  /** Ask the window to close. Must raise a close request, never destroy/exit. */
  close(): Promise<void>;
  isMaximized(): Promise<boolean>;
  isFullscreen(): Promise<boolean>;
}

export function platformFromUserAgent(userAgent: string): Exclude<ChromePlatform, "browser"> {
  if (isMacPlatform(userAgent)) return "macos";
  if (/windows|win32|win64/i.test(userAgent)) return "windows";
  return "linux";
}

const BROWSER_CONTROLLER: WindowController = {
  platform: "browser",
  minimize: async () => {},
  toggleMaximize: async () => {},
  close: async () => {},
  isMaximized: async () => false,
  isFullscreen: async () => false,
};

/** The real controller: the current Tauri window, or a no-op outside the native shell. */
export function nativeWindowController(userAgent = typeof navigator === "undefined" ? "" : navigator.userAgent): WindowController {
  if (!isTauri()) return BROWSER_CONTROLLER;
  return {
    platform: platformFromUserAgent(userAgent),
    minimize: () => getCurrentWindow().minimize(),
    toggleMaximize: () => getCurrentWindow().toggleMaximize(),
    close: () => getCurrentWindow().close(),
    isMaximized: () => getCurrentWindow().isMaximized(),
    isFullscreen: () => getCurrentWindow().isFullscreen(),
  };
}

export class WindowChromeStore {
  platform = $state<ChromePlatform>("browser");
  maximized = $state(false);
  fullscreen = $state(false);
  private controller: WindowController = BROWSER_CONTROLLER;

  /** Windows and Linux draw their own minimize / maximize / close buttons. */
  get customControls(): boolean {
    return this.platform === "windows" || this.platform === "linux";
  }

  /** macOS shows native traffic lights at the top-left, except in full screen. */
  get trafficLights(): boolean {
    return this.platform === "macos" && !this.fullscreen;
  }

  /**
   * Bind a window and keep the maximized / full-screen flags current. The state
   * is re-read on the page's own `resize` event (maximize, restore, snap and
   * full screen all resize the webview), so no host event subscription is needed.
   */
  attach(controller: WindowController, target: Pick<Window, "addEventListener" | "removeEventListener"> | null = typeof window === "undefined" ? null : window): () => void {
    this.controller = controller;
    this.platform = controller.platform;
    void this.refresh();
    if (controller.platform === "browser" || !target) return () => this.detach(controller);
    const onResize = (): void => void this.refresh();
    target.addEventListener("resize", onResize);
    return () => {
      target.removeEventListener("resize", onResize);
      this.detach(controller);
    };
  }

  private detach(controller: WindowController): void {
    if (this.controller !== controller) return;
    this.controller = BROWSER_CONTROLLER;
    this.platform = "browser";
    this.maximized = false;
    this.fullscreen = false;
  }

  async refresh(): Promise<void> {
    const controller = this.controller;
    if (controller.platform === "browser") return;
    try {
      const [maximized, fullscreen] = await Promise.all([controller.isMaximized(), controller.isFullscreen()]);
      if (this.controller !== controller) return;
      this.maximized = maximized;
      this.fullscreen = fullscreen;
    } catch {
      // Reading window state is cosmetic (which glyph to draw); keep the last value.
    }
  }

  minimize(): Promise<void> {
    return this.controller.minimize();
  }

  async toggleMaximize(): Promise<void> {
    await this.controller.toggleMaximize();
    await this.refresh();
  }

  close(): Promise<void> {
    return this.controller.close();
  }
}

export const windowChrome = new WindowChromeStore();
