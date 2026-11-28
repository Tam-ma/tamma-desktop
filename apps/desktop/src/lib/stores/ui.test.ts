import { describe, expect, it } from "vitest";
import { LAYOUT_STORAGE_KEY, UiStore } from "./ui.svelte";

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

describe("UiStore (locked 4-zone layout)", () => {
  it("defaults to left + dock open and the right pane collapsed", () => {
    const ui = new UiStore(memoryStorage());
    expect(ui.showLeft).toBe(true);
    expect(ui.showDock).toBe(true);
    expect(ui.showRight).toBe(false);
    expect(ui.autoOpen).toBe(true);
  });

  it("Zen hides left, right and bottom together and restores them", () => {
    const ui = new UiStore(memoryStorage());
    ui.toggleRight();
    ui.toggleZen();
    expect([ui.showLeft, ui.showRight, ui.showDock, ui.showDockStrip]).toEqual([false, false, false, false]);
    ui.toggleZen();
    expect([ui.showLeft, ui.showRight, ui.showDock]).toEqual([true, true, true]);
  });

  it("a pane toggle during Zen leaves Zen and shows only that pane", () => {
    const ui = new UiStore(memoryStorage());
    ui.toggleZen();
    ui.toggleLeft();
    expect(ui.zen).toBe(false);
    expect([ui.showLeft, ui.showRight, ui.showDock]).toEqual([true, false, false]);
    expect(ui.showDockStrip).toBe(true);
  });

  it("dock collapses to the 1-line strip and maximizes", () => {
    const ui = new UiStore(memoryStorage());
    ui.toggleDock();
    expect(ui.showDock).toBe(false);
    expect(ui.showDockStrip).toBe(true);
    ui.toggleDockMaximize();
    expect(ui.dockMode).toBe("maximized");
    ui.toggleDockMaximize();
    expect(ui.dockMode).toBe("open");
  });

  it("auto-opens the right pane on attention, unless toggled off", () => {
    const ui = new UiStore(memoryStorage());
    ui.attention("simulator");
    expect(ui.showRight).toBe(true);
    expect(ui.rightTab).toBe("simulator");

    const off = new UiStore(memoryStorage());
    off.setAutoOpen(false);
    off.attention("lawh");
    expect(off.showRight).toBe(false);
    expect(off.attentionBadges.lawh).toBe(true);
  });

  it("does not break Zen focus for attention; it badges instead", () => {
    const ui = new UiStore(memoryStorage());
    ui.toggleZen();
    ui.attention("browser");
    expect(ui.zen).toBe(true);
    expect(ui.attentionBadges.browser).toBe(true);
  });

  it("persists Auto-open and layout across restarts, ignoring corrupt data", () => {
    const storage = memoryStorage();
    const a = new UiStore(storage);
    a.setAutoOpen(false);
    a.toggleLeft();
    const b = new UiStore(storage);
    expect(b.autoOpen).toBe(false);
    expect(b.leftOpen).toBe(false);

    storage.setItem(LAYOUT_STORAGE_KEY, JSON.stringify({ dockMode: "sideways", autoOpen: "yes", leftOpen: false }));
    const c = new UiStore(storage);
    expect(c.dockMode).toBe("open");
    expect(c.autoOpen).toBe(true);
    expect(c.leftOpen).toBe(false);

    storage.setItem(LAYOUT_STORAGE_KEY, "{not json");
    expect(new UiStore(storage).leftOpen).toBe(true);
  });
});
