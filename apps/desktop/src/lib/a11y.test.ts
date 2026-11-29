import { afterEach, describe, expect, it } from "vitest";
import { UiStore, cycleFocusRegion, focusRegions } from "./stores/ui.svelte";

function mount(): HTMLElement {
  // DOM order deliberately differs from the canonical order; the dock nests in main.
  document.body.innerHTML = `
    <div data-focus-region="right" tabindex="-1" id="right"><button id="rb">r</button></div>
    <div data-focus-region="left" tabindex="-1" id="left"><button id="lb">l</button></div>
    <section data-focus-region="main" tabindex="-1" id="main">
      <button id="mb">m</button>
      <section data-focus-region="dock" tabindex="-1" id="dock"><button id="db">d</button></section>
    </section>`;
  return document.body;
}

afterEach(() => {
  document.body.innerHTML = "";
});

describe("F6 landmark cycling", () => {
  it("orders LeftNav → MainCanvas → BottomDock → RightInspector", () => {
    mount();
    expect(focusRegions().map((r) => r.id)).toEqual(["left", "main", "dock", "right"]);
  });

  it("cycles forward and back, treating the innermost region as current", () => {
    mount();
    const seen: string[] = [];
    for (let i = 0; i < 5; i++) {
      cycleFocusRegion(1);
      seen.push(document.activeElement?.id ?? "");
    }
    expect(seen).toEqual(["left", "main", "dock", "right", "left"]);
    (document.getElementById("db") as HTMLElement).focus();
    cycleFocusRegion(1);
    expect(document.activeElement?.id).toBe("right");
    (document.getElementById("db") as HTMLElement).focus();
    cycleFocusRegion(-1);
    expect(document.activeElement?.id).toBe("main");
  });

  it("skips hidden zones (they are simply not in the DOM)", () => {
    mount();
    document.getElementById("left")?.remove();
    expect(focusRegions().map((r) => r.id)).toEqual(["main", "dock", "right"]);
  });
});

describe("Escape focus restoration", () => {
  it("returns focus to the element focused before the palette opened", () => {
    mount();
    const ui = new UiStore(null);
    (document.getElementById("mb") as HTMLElement).focus();
    ui.openPalette();
    expect(ui.paletteOpen).toBe(true);
    (document.getElementById("rb") as HTMLElement).focus(); // focus moved into the dialog
    ui.paletteOpen = false;
    expect(ui.restoreFocus()).toBe(true);
    expect(document.activeElement?.id).toBe("mb");
    expect(ui.restoreFocus()).toBe(false);
  });
});

describe("themes", () => {
  it("supports dark, light, high-contrast and system", () => {
    const ui = new UiStore(null);
    ui.setTheme("high-contrast");
    expect(document.documentElement.dataset["theme"]).toBe("high-contrast");
    expect(ui.resolvedTheme).toBe("high-contrast");
    ui.toggleTheme();
    expect(ui.theme).toBe("light");
    ui.toggleTheme();
    expect(ui.theme).toBe("dark");
    ui.setTheme("system");
    expect(document.documentElement.dataset["theme"]).toBeUndefined();
  });
});
