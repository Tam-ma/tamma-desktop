import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "../i18n/i18n.svelte";
import { INBOX_STORAGE_KEY, REVERSIBILITY, ReversibleStore, snoozePresets, UNDO_WINDOW_MS, type Clock } from "./actions.svelte";

class FakeClock implements Clock {
  t = Date.UTC(2026, 10, 28, 12, 0, 0);
  timers: { at: number; fn: () => void; id: number }[] = [];
  private seq = 0;
  now() { return this.t; }
  setTimeout(fn: () => void, ms: number) { const id = ++this.seq; this.timers.push({ at: this.t + ms, fn, id }); return id; }
  clearTimeout(h: unknown) { this.timers = this.timers.filter((x) => x.id !== h); }
  advance(ms: number) {
    this.t += ms;
    for (const x of this.timers.filter((y) => y.at <= this.t)) { this.timers = this.timers.filter((y) => y !== x); x.fn(); }
  }
}

describe("reversible inbox actions (D6-5)", () => {
  let clock: FakeClock;
  let r: ReversibleStore;
  beforeEach(() => {
    localStorage.clear();
    i18n.setLocale("en");
    clock = new FakeClock();
    r = new ReversibleStore(clock, localStorage);
  });

  it("every action has an inverse that maps back to itself", () => {
    for (const [kind, spec] of Object.entries(REVERSIBILITY)) expect(REVERSIBILITY[spec.inverse].inverse).toBe(kind);
    expect(REVERSIBILITY.settle.class).toBe("with_cost");
  });

  it("shows the undo chip for exactly 8 seconds", () => {
    expect(UNDO_WINDOW_MS).toBe(8000);
    r.perform("archive", "d1", "Approve CSP");
    expect(r.undo).not.toBeNull();
    clock.advance(7999);
    expect(r.undo).not.toBeNull();
    clock.advance(1);
    expect(r.undo).toBeNull();
    expect(r.flagsOf("d1").archived).toBe(true);
  });

  it("pauses the countdown while hovered/focused and resumes with the remaining time", () => {
    r.perform("pin", "d1", "x");
    clock.advance(5000);
    r.pauseUndo();
    clock.advance(60_000);
    expect(r.undo?.paused).toBe(true);
    r.resumeUndo();
    clock.advance(2999);
    expect(r.undo).not.toBeNull();
    clock.advance(1);
    expect(r.undo).toBeNull();
  });

  it("undo restores the prior state and is recorded in persistent history", () => {
    const res = r.perform("snooze", "d1", "x", { until: clock.t + 3_600_000 });
    expect(res.ok).toBe(true);
    expect(r.isSnoozed("d1")).toBe(true);
    r.undoNow();
    expect(r.isSnoozed("d1")).toBe(false);
    expect(r.history[0]?.undoneBy).toBeTruthy();
    const again = new ReversibleStore(clock, localStorage);
    expect(again.history.length).toBe(r.history.length);
    expect(localStorage.getItem(INBOX_STORAGE_KEY)).toBeTruthy();
  });

  it("refuses to snooze a pinned card without an explicit resolution, and snooze_wins unpins", () => {
    r.perform("pin", "d1", "x");
    const refused = r.perform("snooze", "d1", "x", { until: clock.t + 1000 });
    expect(refused).toMatchObject({ ok: false, reason: "conflict_pinned" });
    const ok = r.perform("snooze", "d1", "x", { until: clock.t + 1000, resolution: "snooze_wins" });
    expect(ok.ok).toBe(true);
    expect(r.flagsOf("d1").pinned).toBe(false);
    // Undoing restores the pin it displaced.
    if (ok.ok) r.revert(ok.record.id);
    expect(r.flagsOf("d1").pinned).toBe(true);
  });

  it("settle is blocked while a decision is still pending", () => {
    expect(r.perform("settle", "d1", "x", { pendingDecisions: 1 })).toMatchObject({ ok: false, reason: "pending_decision" });
    expect(r.perform("settle", "d1", "x", { pendingDecisions: 0 }).ok).toBe(true);
  });

  it("snoozed cards wake up when their time passes", () => {
    r.perform("snooze", "d1", "x", { until: clock.t + 1000 });
    expect(r.isHidden("d1")).toBe(true);
    clock.advance(1001);
    expect(r.isHidden("d1")).toBe(false);
  });

  it("offers 1h / 4h / tomorrow-09:00 presets with visible wake times", () => {
    const p = snoozePresets(clock.t);
    expect(p.map((x) => x.id)).toEqual(["1h", "4h", "tomorrow"]);
    expect(new Date(p[2]!.until).getHours()).toBe(9);
  });
});
