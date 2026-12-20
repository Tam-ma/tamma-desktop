import { afterEach, describe, expect, it } from "vitest";
import { i18n } from "../i18n/i18n.svelte";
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
  afterEach(() => i18n.setExperimental([]));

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

  it("auto-opens the right pane on attention, unless toggled off or tab is gated", () => {
    const ui = new UiStore(memoryStorage());
    // Gated tabs are ignored when their experimental flag is off.
    ui.attention("simulator");
    expect(ui.showRight).toBe(false);
    expect(ui.rightTab).toBe("overview");
    expect(ui.attentionBadges.simulator).toBe(false);

    // Diff/PR is gated behind showDiffPrTab (off by default).
    ui.attention("diff");
    expect(ui.showRight).toBe(false);
    ui.setShowDiffPrTab(true);
    ui.attention("diff");
    expect(ui.showRight).toBe(true);
    expect(ui.rightTab).toBe("diff");

    i18n.setExperimental(["simulator"]);
    ui.attention("simulator");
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
    expect(ui.attentionBadges.browser).toBe(false);

    ui.setShowDiffPrTab(true);
    ui.attention("diff");
    expect(ui.zen).toBe(true);
    expect(ui.attentionBadges.diff).toBe(true);

    i18n.setExperimental(["browser"]);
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

  it.each(["browser", "simulator"] as const)(
    "preserves a saved %s rightTab across unrelated layout saves while its flag is off",
    (tab) => {
      const storage = memoryStorage();
      i18n.setExperimental([tab]);
      const first = new UiStore(storage);
      first.setRightTab(tab);
      expect(first.rightTab).toBe(tab);

      // Relaunch without the flag: resolved tab falls back to "overview",
      // while unrelated layout saves must leave the persisted tab intact.
      i18n.setExperimental([]);
      const hidden = new UiStore(storage);
      expect(hidden.rightTab).toBe("overview");
      hidden.toggleLeft();
      hidden.setTheme("light");
      expect(hidden.rightTab).toBe("overview");
      expect(JSON.parse(storage.getItem(LAYOUT_STORAGE_KEY) ?? "{}")).toMatchObject({ rightTab: tab });

      // Relaunch with the flag re-enabled: original selection returns.
      const restored = new UiStore(storage);
      expect(restored.rightTab).toBe("overview");
      i18n.setExperimental([tab]);
      expect(restored.rightTab).toBe(tab);
    },
  );

  it("persists the theme, dock panel and usage range; ignores junk", () => {
    const st = memoryStorage();
    const ui = new UiStore(st);
    expect(ui.theme).toBe("system");
    ui.setTheme("light");
    ui.setDockPanel("terminal");
    ui.setUsageRange("7d");
    const back = new UiStore(st);
    back.load();
    expect([back.theme, back.resolvedTheme, back.dockPanel, back.usageRange]).toEqual(["light", "light", "terminal", "7d"]);
    st.setItem(LAYOUT_STORAGE_KEY, JSON.stringify({ theme: "neon", dockPanel: "nope", usageRange: "1y" }));
    const junk = new UiStore(st);
    junk.load();
    expect([junk.theme, junk.dockPanel, junk.usageRange]).toEqual(["system", "threads", "30d"]);
  });

  it("the theme toggle pins the opposite of the effective theme and applies it to <html>", () => {
    const ui = new UiStore(memoryStorage());
    ui.setTheme("dark");
    expect(document.documentElement.dataset["theme"]).toBe("dark");
    ui.toggleTheme();
    expect(ui.theme).toBe("light");
    expect(document.documentElement.dataset["theme"]).toBe("light");
    ui.setTheme("system");
    expect(document.documentElement.dataset["theme"]).toBeUndefined();
  });

  it("⌘U toggles Usage & Limits and openUsage picks the tab", () => {
    const ui = new UiStore(memoryStorage());
    ui.dispatch("openUsage");
    expect(ui.view).toBe("providers");
    ui.dispatch("openUsage");
    expect(ui.view).toBe("orc");
    ui.openUsage("limits");
    expect([ui.view, ui.usageTab]).toEqual(["providers", "limits"]);
  });
});
