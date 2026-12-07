import { afterEach, expect, it } from "vitest";
import { KeybindingRegistry, resolveUsageShortcut } from "./keybindings";
import { fuzzyFilter } from "./shell/fuzzy";

afterEach(() => localStorage.clear());

it("restores a plus-key shortcut and preserves it after a modifier-only reassignment is refused", () => {
  const keys = new KeybindingRegistry(localStorage);
  expect(keys.set("openPalette", "Mod++")).toEqual({ ok: true });
  expect(keys.set("openPalette", "Mod+Shift")).toEqual({ ok: false, reason: "invalid" });
  const loaded = new KeybindingRegistry(localStorage);
  expect(loaded.resolve(new KeyboardEvent("keydown", { key: "+", ctrlKey: true }), false)).toBe("openPalette");
  expect(loaded.resolve(new KeyboardEvent("keydown", { key: "Dead", ctrlKey: true }), false)).toBeNull();
});

it("switches the usage view to Limits using its unmodified shortcut", () => {
  expect(resolveUsageShortcut(new KeyboardEvent("keydown", { key: "l" }), false)).toEqual({ tab: "limits" });
});

it("finds multiword palette entries when the input abbreviates each word", () => {
  const items = ["Open project settings", "Project status", "Close window"];
  expect(fuzzyFilter(items, "pr st", item => item)).toEqual(["Project status", "Open project settings"]);
});
