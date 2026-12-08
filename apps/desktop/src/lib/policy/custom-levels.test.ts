/**
 * Per-action custom levels were removed: Tamma drops saved ones when it starts and Desktop
 * says so once. The levels shown are Tamma's built-in ones.
 */
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Effect } from "../stores/reducer";
import { DaemonStore } from "../stores/daemon.svelte";
import { en } from "../i18n/catalog.en";
import { builtInLevels, customLevelsNoticePending, dismissCustomLevelsNotice } from "./custom-levels";

function memoryStorage(): Pick<Storage, "getItem" | "setItem"> {
  const m = new Map<string, string>();
  return { getItem: (k) => m.get(k) ?? null, setItem: (k, v) => void m.set(k, v) };
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("custom levels removed notice", () => {
  it("stays until dismissed, and stays dismissed across restarts", () => {
    const storage = memoryStorage();
    expect(customLevelsNoticePending(null, storage)).toBe(false);
    expect(customLevelsNoticePending("2026-12-01T00:00:00.000Z", storage)).toBe(true);
    // Reading it again (another start) still shows it: nothing marks it seen but a dismissal.
    expect(customLevelsNoticePending("2026-12-01T00:00:00.000Z", storage)).toBe(true);
    dismissCustomLevelsNotice("2026-12-01T00:00:00.000Z", storage);
    expect(customLevelsNoticePending("2026-12-01T00:00:00.000Z", storage)).toBe(false);
    // A later removal shows again.
    expect(customLevelsNoticePending("2026-12-02T00:00:00.000Z", storage)).toBe(true);
  });

  it("shows when storage is blocked rather than hiding it", () => {
    const blocked = { getItem: () => { throw new Error("blocked"); }, setItem: () => { throw new Error("blocked"); } };
    expect(customLevelsNoticePending("2026-12-01T00:00:00.000Z", blocked)).toBe(true);
    expect(() => dismissCustomLevelsNotice("2026-12-01T00:00:00.000Z", blocked)).not.toThrow();
  });

  it("the daemon store records the removal and the built-in levels, without a passing toast", async () => {
    localStorage.clear();
    const store = new DaemonStore();
    const effects: Effect[] = [];
    store.onEffect((e) => effects.push(e));
    vi.spyOn(store, "call").mockResolvedValue({
      value: 75,
      custom_levels_removed_at: "2026-12-01T10:00:00.000Z",
      built_in_levels: [
        { key: "effect:git.push", label: "Push a branch", kind: "action", level: 80, escalatable: true },
        { key: "document-type:plan", label: "Accept a plan", kind: "document", level: null, escalatable: true },
        { key: "automation:never", label: "Never waits", level: null, escalatable: false },
      ],
    } as never);
    await store.readAutonomy();
    expect(store.customLevelsRemovedAt).toBe("2026-12-01T10:00:00.000Z");
    expect(effects.filter((e) => e.type === "notice")).toEqual([]);
    expect(en["autonomy.customLevelsRemoved"]).toBe("Per-action custom levels were removed; Tamma now uses its built-in levels.");
    // The built-in levels feed the read-only view; the dial keeps its short list.
    expect(store.builtInLevels).toEqual([
      { actionClass: "effect:git.push", label: "Push a branch", at: 80, kind: "action" },
      { actionClass: "document-type:plan", label: "Accept a plan", at: null, kind: "document" },
    ]);
  });

  it("no notice when nothing was dropped", async () => {
    localStorage.clear();
    const store = new DaemonStore();
    const effects: Effect[] = [];
    store.onEffect((e) => effects.push(e));
    vi.spyOn(store, "call").mockResolvedValue({ value: 75, custom_levels_removed_at: null } as never);
    await store.readAutonomy();
    expect(store.customLevelsRemovedAt).toBeNull();
    expect(effects.filter((e) => e.type === "notice")).toEqual([]);
  });

  it("ignores malformed level rows", () => {
    expect(builtInLevels(null)).toEqual([]);
    expect(builtInLevels([{ key: 1 }, "x", { key: "a", label: "A", level: 1.5, escalatable: true }])).toEqual([{ actionClass: "a", label: "A", at: null, kind: "action" }]);
  });
});
