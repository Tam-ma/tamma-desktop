import { describe, expect, it } from "vitest";
import { DEFAULT_BINDINGS, KEYBINDINGS_STORAGE_KEY, KeybindingRegistry, SHORTCUT_ACTIONS, chordFromEvent, chordLabel, normalizeChord, type KeyLike } from "./keybindings";

function memoryStorage(): Storage {
  const m = new Map<string, string>();
  return {
    get length() {
      return m.size;
    },
    clear: () => m.clear(),
    getItem: (k) => m.get(k) ?? null,
    key: (i) => [...m.keys()][i] ?? null,
    removeItem: (k) => void m.delete(k),
    setItem: (k, v) => void m.set(k, v),
  };
}

const ev = (key: string, mods: Partial<KeyLike> = {}): KeyLike => ({ key, code: /^[a-z]$/i.test(key) ? `Key${key.toUpperCase()}` : undefined, metaKey: false, ctrlKey: false, shiftKey: false, altKey: false, ...mods }) as KeyLike;

describe("chord grammar", () => {
  it("normalizes modifiers into a canonical order", () => {
    expect(normalizeChord("shift+mod+b")).toBe("Mod+Shift+B");
    expect(normalizeChord("Cmd+K")).toBe("Mod+K");
    expect(normalizeChord("F6")).toBe("F6");
    expect(normalizeChord("Shift+F6")).toBe("Shift+F6");
    expect(normalizeChord("Mod+\\")).toBe("Mod+\\");
  });

  it("refuses chords that would fire while typing", () => {
    for (const bad of ["K", "Shift+K", "Mod+Mod+K", "Mod+K+J", "Mod+", "", "Mod+Hyper"]) expect(normalizeChord(bad), bad).toBeNull();
  });

  it("maps events per platform and labels them", () => {
    expect(chordFromEvent(ev("k", { metaKey: true }), true)).toBe("Mod+K");
    expect(chordFromEvent(ev("k", { ctrlKey: true }), false)).toBe("Mod+K");
    expect(chordFromEvent(ev("k", { metaKey: true }), false)).toBeNull();
    expect(chordFromEvent(ev("Shift", { shiftKey: true }), true)).toBeNull();
    expect(chordFromEvent(ev("F6", { shiftKey: true }), true)).toBe("Shift+F6");
    expect(chordLabel("Mod+Shift+B", true)).toBe("⌘⇧B");
    expect(chordLabel("Mod+Shift+B", false)).toBe("Ctrl+Shift+B");
  });
});

describe("KeybindingRegistry", () => {
  it("ships conflict-free defaults matching the locked layout", () => {
    const r = new KeybindingRegistry(memoryStorage());
    expect(r.conflicts()).toEqual([]);
    expect(r.resolve(ev("k", { metaKey: true }), true)).toBe("openPalette");
    expect(r.resolve(ev("b", { metaKey: true, shiftKey: true }), true)).toBe("toggleRight");
    expect(r.resolve(ev("F6"), true)).toBe("cycleRegion");
    expect(r.resolve(ev("F6", { shiftKey: true }), true)).toBe("cycleRegionBack");
    expect(Object.keys(r.bindings()).sort()).toEqual([...SHORTCUT_ACTIONS].sort());
  });

  it("rebinds, persists and resets", () => {
    const storage = memoryStorage();
    const r = new KeybindingRegistry(storage);
    expect(r.set("openPalette", "Mod+P")).toEqual({ ok: true });
    expect(r.resolve(ev("p", { ctrlKey: true }), false)).toBe("openPalette");
    expect(r.resolve(ev("k", { ctrlKey: true }), false)).toBeNull();
    expect(JSON.parse(storage.getItem(KEYBINDINGS_STORAGE_KEY) ?? "{}")).toEqual({ openPalette: "Mod+P" });
    const reloaded = new KeybindingRegistry(storage);
    expect(reloaded.binding("openPalette")).toBe("Mod+P");
    expect(reloaded.isCustom("openPalette")).toBe(true);
    reloaded.reset("openPalette");
    expect(reloaded.binding("openPalette")).toBe(DEFAULT_BINDINGS.openPalette);
    reloaded.set("toggleDock", "Mod+Alt+J");
    reloaded.reset();
    expect(reloaded.bindings()).toEqual(DEFAULT_BINDINGS);
  });

  it("refuses conflicting and invalid bindings", () => {
    const r = new KeybindingRegistry(memoryStorage());
    expect(r.set("toggleDock", "Mod+K")).toEqual({ ok: false, reason: "conflict", with: "openPalette" });
    expect(r.set("toggleDock", "J")).toEqual({ ok: false, reason: "invalid" });
    expect(r.binding("toggleDock")).toBe("Mod+J");
    // Re-binding an action to its own chord is not a conflict.
    expect(r.set("toggleDock", "Mod+J")).toEqual({ ok: true });
  });

  it("drops corrupted or conflicting persisted overrides", () => {
    const storage = memoryStorage();
    storage.setItem(KEYBINDINGS_STORAGE_KEY, JSON.stringify({ toggleDock: "Mod+K", toggleZen: 42, openUsage: "nope" }));
    const r = new KeybindingRegistry(storage);
    expect(r.conflicts()).toEqual([]);
    expect(r.bindings()).toEqual(DEFAULT_BINDINGS);
    storage.setItem(KEYBINDINGS_STORAGE_KEY, "{not json");
    expect(new KeybindingRegistry(storage).bindings()).toEqual(DEFAULT_BINDINGS);
  });
});

it("preserves saved shortcuts that predate the new File commands", () => {
  const storage = memoryStorage();
  storage.setItem(KEYBINDINGS_STORAGE_KEY, JSON.stringify({
    openPalette: "Mod+O", toggleDock: "Mod+,", toggleLeft: "Alt+F", openUsage: "Mod+Q",
  }));
  const keys = new KeybindingRegistry(storage);
  expect(keys.resolve(ev("o", {ctrlKey: true}), false)).toBe("openPalette");
  expect(keys.resolve(ev(",", {ctrlKey: true}), false)).toBe("toggleDock");
  expect(keys.resolve(ev("f", {altKey: true}), false)).toBe("toggleLeft");
  expect(keys.resolve(ev("q", {ctrlKey: true}), false)).toBe("openUsage");
  expect(keys.conflicts()).toEqual([]);
  expect(keys.label("addProject", false)).toBe("");
  keys.reset("openPalette");
  expect(keys.resolve(ev("o", {ctrlKey: true}), false)).toBe("addProject");
  expect(keys.resolve(ev("f", {altKey: true}), true)).toBe("toggleLeft");
  keys.reset();
  expect(keys.resolve(ev("f", {altKey: true}), true)).toBeNull();
});

it("resolves File commands using physical letter and comma keys on Arabic layouts", () => {
  const keys = new KeybindingRegistry();
  expect(keys.resolve(ev("خ", {code: "KeyO", ctrlKey: true}), false)).toBe("addProject");
  expect(keys.resolve(ev("و", {code: "Comma", ctrlKey: true}), false)).toBe("openSettings");
});
