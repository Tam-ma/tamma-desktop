import { afterEach, expect, it, vi } from "vitest";
import { INBOX_STORAGE_KEY, ReversibleStore } from "./actions.svelte";

afterEach(() => { localStorage.removeItem(INBOX_STORAGE_KEY); vi.useRealTimers(); });

it("can undo a persisted unsnooze with no recorded wake time", () => {
  vi.useFakeTimers();
  vi.setSystemTime(123456);
  localStorage.setItem(INBOX_STORAGE_KEY, JSON.stringify({ history: [{
    id: "old", kind: "unsnooze", targetId: "card", targetLabel: "Review", at: 100, actor: "you",
    resolution: null, undoneBy: null,
  }] }));
  const store = new ReversibleStore();
  expect(store.revert("old")).toMatchObject({ ok: true, record: { kind: "snooze", targetId: "card" } });
  const restored = new ReversibleStore();
  expect(restored.flagsOf("card").snoozedUntil).toBe(123456 + 3600000);
  expect(restored.history.filter((r) => r.targetId === "card")[0]?.undoneBy).toBe(restored.history.filter((r) => r.targetId === "card")[1]?.id);
});
