import { describe, expect, it } from "vitest";
import { fuzzyFilter, fuzzyScore } from "./fuzzy";

describe("fuzzy palette matching", () => {
  it("matches subsequences and rejects non-matches", () => {
    expect(fuzzyScore("", "anything")).toBe(1);
    expect(fuzzyScore("ul", "Usage & Limits")).toBeGreaterThan(0);
    expect(fuzzyScore("oit", "Open in terminal (tamma attach)")).toBeGreaterThan(0);
    expect(fuzzyScore("zzz", "Usage & Limits")).toBe(0);
  });

  it("ranks prefixes and word starts above scattered hits", () => {
    expect(fuzzyScore("usage", "Usage & Limits")).toBe(1);
    expect(fuzzyScore("term", "Open in terminal")).toBeGreaterThan(fuzzyScore("term", "Toggle right pane: external memory"));
    const items = ["Toggle right pane", "Theme: High contrast", "Open in terminal (tamma attach)", "Keybindings…"];
    expect(fuzzyFilter(items, "high", (x) => x)[0]).toBe("Theme: High contrast");
    expect(fuzzyFilter(items, "attach", (x) => x)).toEqual(["Open in terminal (tamma attach)"]);
    expect(fuzzyFilter(items, "", (x) => x)).toEqual(items);
  });
});
