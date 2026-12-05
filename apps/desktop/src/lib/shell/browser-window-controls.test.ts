import { expect, it, vi } from "vitest";
import { nativeWindowController, WindowChromeStore, type WindowController } from "./window-chrome.svelte";

it("keeps the browser in its normal state after window-control requests", async () => {
  const controller = nativeWindowController();
  expect(controller.platform).toBe("browser");
  const store = new WindowChromeStore();
  const detach = store.attach(controller);
  await store.minimize();
  await store.toggleMaximize();
  await store.close();
  expect(await controller.isMaximized()).toBe(false);
  expect(await controller.isFullscreen()).toBe(false);
  expect(store.customControls).toBe(false);
  expect(store.maximized).toBe(false);
  detach();
});

it("ignores a stale fullscreen reply after a replacement window was attached", async () => {
  const store = new WindowChromeStore();
  let resolve!: (full: boolean) => void;
  const stale = new Promise<boolean>(yes => { resolve = yes; });
  const oldWindow: WindowController = {
    ...nativeWindowController(), platform: "macos", isFullscreen: () => stale,
    labelButtons: vi.fn(async () => { throw new Error("Window closed"); }),
  };
  const detachOld = store.attach(oldWindow, null);
  const oldRefresh = store.refresh();
  await store.labelNativeButtons({ close: "Close", minimize: "Minimize", zoom: "Zoom" });
  const detachNew = store.attach({ ...oldWindow, platform: "windows", isFullscreen: async () => false }, null);
  await store.refresh();
  resolve(true);
  await oldRefresh;
  detachOld();
  expect(store.platform).toBe("windows");
  expect(store.fullscreen).toBe(false);
  expect(store.customControls).toBe(true);
  detachNew();
  expect(store.platform).toBe("browser");
});
