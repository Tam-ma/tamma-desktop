import { describe, expect, it } from "vitest";
import { isMacPlatform, resolveShortcut, resolveUsageShortcut, type KeyLike } from "./keybindings";

const k = (key: string, mods: Partial<KeyLike> = {}): KeyLike => ({
  key,
  metaKey: false,
  ctrlKey: false,
  shiftKey: false,
  altKey: false,
  ...mods,
});

describe("resolveShortcut", () => {
  it("maps the locked 4-zone bindings on macOS", () => {
    expect(resolveShortcut(k("b", { metaKey: true }), true)).toBe("toggleLeft");
    expect(resolveShortcut(k("B", { metaKey: true, shiftKey: true }), true)).toBe("toggleRight");
    expect(resolveShortcut(k("j", { metaKey: true }), true)).toBe("toggleDock");
    expect(resolveShortcut(k("\\", { metaKey: true }), true)).toBe("toggleZen");
    expect(resolveShortcut(k("k", { metaKey: true }), true)).toBe("openPalette");
  });

  it("uses Ctrl instead of ⌘ on Windows/Linux", () => {
    expect(resolveShortcut(k("b", { ctrlKey: true }), false)).toBe("toggleLeft");
    expect(resolveShortcut(k("b", { metaKey: true }), false)).toBeNull();
    expect(resolveShortcut(k("b", { ctrlKey: true }), true)).toBeNull();
  });

  it("falls back to physical key codes for non-US layouts", () => {
    expect(resolveShortcut(k("#", { metaKey: true, code: "Backslash" }), true)).toBe("toggleZen");
  });

  it("ignores unbound, alt-modified and shifted non-B chords", () => {
    expect(resolveShortcut(k("b"), true)).toBeNull();
    expect(resolveShortcut(k("b", { metaKey: true, altKey: true }), true)).toBeNull();
    expect(resolveShortcut(k("J", { metaKey: true, shiftKey: true }), true)).toBeNull();
    expect(resolveShortcut(k("x", { metaKey: true }), true)).toBeNull();
  });

  it("cycles focus regions with F6 / ⇧F6", () => {
    expect(resolveShortcut(k("F6"), true)).toBe("cycleRegion");
    expect(resolveShortcut(k("F6", { shiftKey: true }), false)).toBe("cycleRegionBack");
  });

  it("detects mac platforms", () => {
    expect(isMacPlatform("Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)")).toBe(true);
    expect(isMacPlatform("Mozilla/5.0 (X11; Linux x86_64)")).toBe(false);
  });
});

describe("Usage & Limits shortcuts", () => {
  it("⌘U / Ctrl+U opens Usage & Limits", () => {
    expect(resolveShortcut(k("u", { metaKey: true }), true)).toBe("openUsage");
    expect(resolveShortcut(k("u", { ctrlKey: true }), false)).toBe("openUsage");
    expect(resolveShortcut(k("u", { metaKey: true }), false)).toBeNull();
  });

  it("U / L switch tabs and ⌘⇧1–4 pick the range (also by key code)", () => {
    expect(resolveUsageShortcut(k("u"), true)).toEqual({ tab: "usage" });
    expect(resolveUsageShortcut(k("L"), true)).toEqual({ tab: "limits" });
    expect(resolveUsageShortcut(k("u", { altKey: true }), true)).toBeNull();
    expect(resolveUsageShortcut(k("1", { metaKey: true, shiftKey: true }), true)).toEqual({ range: "24h" });
    expect(resolveUsageShortcut(k("@", { metaKey: true, shiftKey: true, code: "Digit2" }), true)).toEqual({ range: "7d" });
    expect(resolveUsageShortcut(k("4", { ctrlKey: true, shiftKey: true }), false)).toEqual({ range: "90d" });
    expect(resolveUsageShortcut(k("5", { metaKey: true, shiftKey: true }), true)).toBeNull();
  });
});
