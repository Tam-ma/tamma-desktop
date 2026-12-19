import { afterEach, expect, it, vi } from "vitest";
import { UiStore } from "./ui.svelte";

afterEach(() => { document.body.replaceChildren(); vi.unstubAllGlobals(); });

it("cycles nested landmarks in keyboard order in both directions, starting outside the layout", () => {
  const ui = new UiStore(null);
  const outside = document.createElement("button");
  function landmark(name: string, parent: HTMLElement = document.body) {
    const element = document.createElement("section");
    element.dataset["focusRegion"] = name;
    element.tabIndex = -1;
    parent.append(element);
    return element;
  }
  document.body.append(outside);
  outside.focus();
  ui.dispatch("cycleRegion");
  expect(outside).toHaveFocus();
  const main = landmark("main");
  const dock = landmark("dock", main);
  const left = landmark("left");
  ui.dispatch("cycleRegionBack");
  expect(dock).toHaveFocus();
  ui.dispatch("cycleRegion");
  expect(left).toHaveFocus();
  ui.dispatch("cycleRegion");
  expect(main).toHaveFocus();
  ui.dispatch("cycleRegionBack");
  expect(left).toHaveFocus();
});

it("remembers the original focus across both invocations of the autonomy dial shortcut", () => {
  const ui = new UiStore(null);
  const trigger = document.createElement("button");
  const dial = document.createElement("button");
  document.body.append(trigger, dial);
  trigger.focus();
  ui.dispatch("openDial");
  expect(ui.dialOpen).toBe(true);
  dial.focus();
  ui.dispatch("openDial");
  expect(ui.dialOpen).toBe(false);
  expect(ui.restoreFocus()).toBe(true);
  expect(trigger).toHaveFocus();
});

it("badges incoming changes only when the corresponding inspector is out of view", () => {
  const ui = new UiStore(null);
  ui.setShowDiffPrTab(true);
  ui.openRight("diff");
  ui.setAutoOpen(false);
  ui.attention("diff");
  expect(ui.attentionBadges.diff).toBe(false);
  ui.attention("lawh");
  expect(ui.attentionBadges.lawh).toBe(true);
  expect(ui.rightTab).toBe("diff");
  ui.openRight("lawh");
  expect(ui.attentionBadges.lawh).toBe(false);
});

it("pins the dark theme when the theme shortcut switches away from the system's light theme", () => {
  const ui = new UiStore(null);
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: query === "(prefers-color-scheme: light)" }));
  ui.setTheme("system");
  expect(ui.resolvedTheme).toBe("light");
  ui.toggleTheme();
  expect(document.documentElement.dataset["theme"]).toBe("dark");
  ui.setTheme("system");
});

it("reopens pairing without reusing the session from an earlier device link", () => {
  const ui = new UiStore(null);
  ui.openPairing("previous");
  const first = ui.pairingLaunch!.nonce;
  ui.clearPairingLaunch();
  ui.openPairing();
  expect(ui.pairingLaunch).toEqual({ sessionId: null, nonce: first + 1 });
  expect([ui.view, ui.settingsSection, ui.settingsPage]).toEqual(["preferences", "devices", "devices"]);
});
