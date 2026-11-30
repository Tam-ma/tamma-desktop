import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "../i18n/i18n.svelte";
import { Announcer, ANNOUNCE_FAMILIES, DEDUPE_WINDOW_MS, RATE_LIMIT_MS, VERBOSITY_STORAGE_KEY, type AnnouncerClock } from "./announcer.svelte";

class FakeClock implements AnnouncerClock {
  t = 1_000_000;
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

describe("ARIA live announcer (D6-6)", () => {
  let clock: FakeClock;
  let a: Announcer;
  beforeEach(() => {
    localStorage.clear();
    i18n.setLocale("en");
    clock = new FakeClock();
    a = new Announcer(clock, localStorage);
  });

  it("speaks decisions assertively and workflow changes politely", () => {
    a.announce("decision", { title: "Approve CSP", state: "pending" });
    expect(a.assertive).toBe("Decision needed: Approve CSP");
    clock.advance(RATE_LIMIT_MS);
    a.announce("workflow", { name: "tamma", status: "running" });
    expect(a.polite).toBe("tamma running");
  });

  it("quiet mode stays silent for routine families but never for decisions or errors", () => {
    a.setVerbosity("quiet");
    expect(a.announce("workflow", { name: "x", status: "running" })).toBe("");
    expect(a.announce("policy", { old: 70, new: 80, surface: "status bar" })).toBe("");
    expect(a.announce("decision", { title: "Merge", state: "pending" })).toBe("Decision: Merge");
    clock.advance(RATE_LIMIT_MS);
    expect(a.announce("error", { message: "boom" })).toBe("Error: boom");
    expect(localStorage.getItem(VERBOSITY_STORAGE_KEY)).toBe("quiet");
  });

  it("verbose mode explains the mid-run policy rule", () => {
    a.setVerbosity("verbose");
    expect(a.render("policy", { old: 75, new: 90, surface: "status bar" })).toMatch(/next gate/);
  });

  it("dedupes repeats inside the window and coalesces bursts into one utterance", () => {
    a.announce("transport", { state: "connected" });
    expect(a.announce("transport", { state: "connected" })).toBe("");
    a.announce("workflow", { name: "a", status: "running" });
    a.announce("workflow", { name: "b", status: "running" });
    a.announce("workflow", { name: "c", status: "running" });
    clock.advance(RATE_LIMIT_MS);
    expect(a.polite).toBe("a running and 2 more updates");
    expect(a.log).toHaveLength(2);
    clock.advance(DEDUPE_WINDOW_MS + 1);
    expect(a.announce("transport", { state: "connected" })).not.toBe("");
  });

  it("renders every family at every level without leaking {placeholders}", () => {
    a.setVerbosity("verbose");
    const params = { name: "n", status: "s", phase: "p", title: "t", state: "s", from: "f", to: "t", reason: "r", account: "a", pct: 1, old: 1, new: 2, surface: "x", action: "a", target: "t", until: "u", message: "m" };
    for (const f of ANNOUNCE_FAMILIES) expect(a.render(f, params)).not.toMatch(/[{}]/);
  });

  it("announces in Arabic after a locale switch", () => {
    i18n.setExperimental(["arabic"]);
    try {
      i18n.setLocale("ar");
      expect(a.render("decision", { title: "دمج", state: "pending" })).toContain("دمج");
    } finally {
      i18n.setExperimental([]);
      i18n.setLocale("en");
    }
  });
});
