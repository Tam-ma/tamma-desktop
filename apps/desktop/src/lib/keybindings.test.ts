import { describe, expect, it } from "vitest";
import { isMacPlatform, resolveUsageShortcut, type KeyLike } from "./keybindings";

const k = (key: string, mods: Partial<KeyLike> = {}): KeyLike => ({
  key,
  metaKey: false,
  ctrlKey: false,
  shiftKey: false,
  altKey: false,
  ...mods,
});

describe("platform detection", () => {
  it("detects mac platforms", () => {
    expect(isMacPlatform("Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)")).toBe(true);
    expect(isMacPlatform("Mozilla/5.0 (X11; Linux x86_64)")).toBe(false);
  });
});

describe("Usage & Limits shortcuts", () => {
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
