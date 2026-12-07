import { expect, it, vi } from "vitest";
import { nativeWindowController, WindowChromeStore } from "./window-chrome.svelte";

const host = vi.hoisted(() => ({ isFullscreen: vi.fn(), isMaximized: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke: vi.fn() }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => host }));

it("updates space reserved for native macOS window buttons after entering and leaving fullscreen", async () => {
  let full = false;
  host.isFullscreen.mockImplementation(async () => full);
  host.isMaximized.mockResolvedValue(false);
  const store = new WindowChromeStore();
  const stop = store.attach(nativeWindowController("Macintosh"), null);
  await store.refresh();
  expect(store.trafficLights).toBe(true);
  full = true;
  await store.refresh();
  expect(store.fullscreen).toBe(true);
  expect(store.trafficLights).toBe(false);
  full = false;
  await store.refresh();
  expect(store.trafficLights).toBe(true);
  stop();
});
