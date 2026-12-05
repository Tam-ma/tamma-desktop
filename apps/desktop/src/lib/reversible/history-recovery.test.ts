import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { INBOX_STORAGE_KEY, ReversibleStore, REVERSIBILITY, type ReversibleKind } from "./actions.svelte";

beforeEach(() => { vi.useFakeTimers(); localStorage.clear(); });
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

const cases = {
  pin: ["pin", "pinned"], unpin: [null, "pinned"],
  archive: ["archive", "archived"], unarchive: [null, "archived"],
  settle: ["settle", "settled"], unsettle: [null, "settled"],
  unsnooze: [null, "snoozedUntil"],
} satisfies Record<Exclude<ReversibleKind, "snooze">, [ReversibleKind | null, string]>;

it.each(Object.entries(cases))("leaves persisted history alone when %s is already satisfied", (kind, [prepare]) => {
  const store = new ReversibleStore();
  if (prepare) store.perform(prepare, "card", "Card");
  const saved = localStorage.getItem(INBOX_STORAGE_KEY);
  expect(store.perform(kind as ReversibleKind, "card", "Card")).toMatchObject({ ok: false, reason: "noop" });
  expect(localStorage.getItem(INBOX_STORAGE_KEY)).toBe(saved);
});

it("retains the original wake time when undoing unsnooze, including a pin set in the meantime", () => {
  const store = new ReversibleStore();
  store.perform("snooze", "card", "Card");
  const until = Date.now() + 3_600_000;
  expect(store.flagsOf("card").snoozedUntil).toBe(until);
  for (const pinned of [false, true]) {
    const unhidden = store.perform("unsnooze", "card", "Card");
    if (!unhidden.ok) throw new Error("expected snoozed card");
    if (pinned) store.perform("pin", "card", "Card");
    expect(store.revert(unhidden.record.id).ok).toBe(true);
    expect(new ReversibleStore().flagsOf("card")).toMatchObject({ pinned: false, snoozedUntil: until });
    expect(store.revert(unhidden.record.id)).toMatchObject({ ok: false, reason: "noop" });
  }
});

it("keeps a pin when preferred and leaves an obsolete history operation unapplied", () => {
  const store = new ReversibleStore();
  const pin = store.perform("pin", "card", "Card");
  if (!pin.ok) throw new Error("expected pin");
  expect(store.perform("snooze", "card", "Card", { resolution: "pin_wins" }).ok).toBe(false);
  expect(store.flagsOf("card")).toMatchObject({ pinned: true, snoozedUntil: null });
  store.perform("unpin", "card", "Card");
  expect(store.revert(pin.record.id).ok).toBe(false);
  expect(store.history.filter((r) => r.targetId === "card")[0]?.undoneBy).toBeNull();
  expect(store.revert("unknown").ok).toBe(false);
  const settle = store.perform("settle", "card", "Card");
  if (!settle.ok) throw new Error("expected settled card");
  expect(store.revert(settle.record.id)).toMatchObject({ ok: true, record: { kind: REVERSIBILITY.settle.inverse } });
  expect(store.flagsOf("card").settled).toBe(false);
});

it("loads partial preferences and tolerates missing storage and undo chips", () => {
  localStorage.setItem(INBOX_STORAGE_KEY, JSON.stringify({ flags: { bad: 3, blank: null, parked: { snoozedUntil: 5 } }, history: {} }));
  let store = new ReversibleStore();
  expect(Object.keys(store.flags)).toEqual(["parked"]);
  expect(store.flagsOf("parked").snoozedUntil).toBe(5);
  expect(store.history).toEqual([]);
  localStorage.setItem(INBOX_STORAGE_KEY, JSON.stringify({ history: [null, 1, { id: "bad", kind: "unknown" }] }));
  expect(new ReversibleStore().history).toEqual([]);
  vi.stubGlobal("localStorage", undefined);
  store = new ReversibleStore();
  store.resumeUndo();
  expect(store.undoNow()).toMatchObject({ ok: false, reason: "noop" });
  store.perform("archive", "card", "Card");
  store.resumeUndo();
  expect(store.isHidden("card")).toBe(true);
});
