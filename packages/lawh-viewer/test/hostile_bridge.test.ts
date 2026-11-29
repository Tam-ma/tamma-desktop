/**
 * Hostile sandbox suite: a malicious published page controls everything it posts. None of
 * these messages may reach the host handler, and nothing about them may be logged.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { applyAppearance, ContentBridge, LIMITS, preserveRootAttributes, type BridgeRequest } from "../src/bridge.js";

const frame = { name: "frame" };
const other = { name: "other" };

function harness() {
  let now = 1_000_000;
  let activation: number | null = null;
  const seen: BridgeRequest[] = [];
  const posted: unknown[] = [];
  const bridge = new ContentBridge({
    frameWindow: frame,
    now: () => now,
    lastActivation: () => activation,
    onRequest: (r) => seen.push(r),
    post: (m) => posted.push(m),
  });
  const send = (data: unknown, source: unknown = frame, origin = "null") => bridge.handle({ source, origin, data });
  const msg = (request: unknown, generation = bridge.currentGeneration) => ({ v: 1, generation, request });
  return {
    bridge, seen, posted, send, msg,
    tick: (ms: number) => (now += ms),
    activate: () => (activation = now),
  };
}

// Key-shaped fixtures built at runtime so repository secret scanners stay quiet.
const fakeSecret = ["sk", "ant", "api03", "x".repeat(24)].join("-");

let logs: ReturnType<typeof vi.spyOn>[] = [];
beforeEach(() => {
  logs = (["log", "info", "warn", "error", "debug"] as const).map((m) => vi.spyOn(console, m).mockImplementation(() => undefined));
});
afterEach(() => {
  for (const l of logs) {
    expect(l).not.toHaveBeenCalled();
    l.mockRestore();
  }
});

describe("hostile content frame", () => {
  it("accepts a well-formed outline from the bound frame", () => {
    const h = harness();
    const r = h.send(h.msg({ type: "outline", entries: [{ id: "intro", title: "Intro", level: 1 }] }));
    expect(r).toEqual({ ok: true, request: { type: "outline", entries: [{ id: "intro", title: "Intro", level: 1 }] } });
  });

  it("drops wrong source, origin and generation", () => {
    const h = harness();
    const good = h.msg({ type: "ready" });
    expect(h.send(good, other)).toEqual({ ok: false, reason: "SOURCE" });
    expect(h.send(good, null)).toEqual({ ok: false, reason: "SOURCE" });
    for (const origin of ["https://content.lawh.example", "https://app.lawh.example", "", "file://"]) {
      expect(h.send(good, frame, origin)).toEqual({ ok: false, reason: "ORIGIN" });
    }
    const stale = h.msg({ type: "ready" });
    h.bridge.rebind();
    expect(h.send(stale)).toEqual({ ok: false, reason: "GENERATION" });
    expect(h.send(h.msg({ type: "ready" }, 0))).toEqual({ ok: false, reason: "GENERATION" });
    expect(h.seen).toEqual([]);
  });

  it("drops malformed, oversized and prototype-polluting payloads", () => {
    const h = harness();
    const bad: unknown[] = [
      null, 42, "ready", [], { v: 2, generation: 1, request: { type: "ready" } },
      h.msg(null), h.msg({ type: "eval", code: "alert(1)" }),
      h.msg({ type: "outline", entries: Array.from({ length: LIMITS.maxOutline + 1 }, (_, i) => ({ id: `s${i}`, title: "t", level: 1 })) }),
      h.msg({ type: "outline", entries: [{ id: "bad id", title: "t", level: 1 }] }),
      h.msg({ type: "outline", entries: [{ id: "a", title: "x".repeat(LIMITS.maxText + 1), level: 1 }] }),
      h.msg({ type: "outline", entries: [{ id: "a", title: "t", level: 9 }] }),
      h.msg({ type: "scroll", anchor: "#x" }),
      h.msg({ type: "scroll", anchor: "a".repeat(65) }),
      h.msg({ type: "media", index: -1, kind: "image" }),
      h.msg({ type: "media", index: 1.5, kind: "image" }),
      h.msg({ type: "media", index: 0, kind: "iframe" }),
      JSON.parse('{"v":1,"generation":1,"request":{"__proto__":{"type":"ready"}}}'),
      Object.assign(Object.create({ type: "ready" }), {}),
      h.msg({ type: "link", href: "x".repeat(LIMITS.maxUrl + 1) }),
    ];
    for (const b of bad) expect(h.send(b).ok).toBe(false);
    expect(h.send({ v: 1, generation: 1, pad: "x".repeat(LIMITS.maxMessageBytes) })).toEqual({ ok: false, reason: "TOO_LARGE" });
    const cyclic: Record<string, unknown> = { v: 1, generation: 1 };
    cyclic["self"] = cyclic;
    expect(h.send(cyclic)).toEqual({ ok: false, reason: "TOO_LARGE" });
    expect(h.seen).toEqual([]);
    expect(({} as Record<string, unknown>)["type"]).toBeUndefined();
  });

  it("only forwards https links after a recent user activation, one per second", () => {
    const h = harness();
    for (const href of ["javascript:alert(1)", "http://example.com", "data:text/html,x", "https://user:pw@example.com", "//example.com", "file:///etc/passwd", "vbscript:x"]) {
      h.activate();
      expect(h.send(h.msg({ type: "link", href }))).toEqual({ ok: false, reason: "LINK_SCHEME" });
    }
    h.tick(10_000);
    expect(h.send(h.msg({ type: "link", href: "https://example.com/a" }))).toEqual({ ok: false, reason: "LINK_ACTIVATION" });
    h.activate();
    expect(h.send(h.msg({ type: "link", href: "https://example.com/a" })).ok).toBe(true);
    expect(h.send(h.msg({ type: "link", href: "https://example.com/b" }))).toEqual({ ok: false, reason: "LINK_ACTIVATION" });
    h.tick(LIMITS.activationWindowMs + 1);
    expect(h.send(h.msg({ type: "link", href: "https://example.com/c" }))).toEqual({ ok: false, reason: "LINK_ACTIVATION" });
    expect(h.seen).toEqual([{ type: "link", href: "https://example.com/a" }]);
  });

  it("rate-limits floods and recovers", () => {
    const h = harness();
    let accepted = 0;
    for (let i = 0; i < 500; i += 1) if (h.send(h.msg({ type: "scroll", anchor: "intro" })).ok) accepted += 1;
    expect(accepted).toBe(LIMITS.burst);
    expect(h.send(h.msg({ type: "scroll", anchor: "intro" }))).toEqual({ ok: false, reason: "RATE_LIMITED" });
    h.tick(1000);
    expect(h.send(h.msg({ type: "scroll", anchor: "intro" })).ok).toBe(true);
  });

  it("never forwards secret-bearing junk and never logs it", () => {
    const h = harness();
    expect(h.send(h.msg({ type: "exfiltrate", secret: fakeSecret })).ok).toBe(false);
    // Unknown fields are stripped: only the parsed, bounded request reaches the host.
    expect(h.send(h.msg({ type: "scroll", anchor: "intro", secret: fakeSecret }))).toEqual({ ok: true, request: { type: "scroll", anchor: "intro" } });
    expect(JSON.stringify(h.seen)).not.toContain(fakeSecret);
  });
});

describe("appearance preservation", () => {
  it("replies to ready and rebind with generation-bound appearance", () => {
    const h = harness();
    h.bridge.setAppearance("dark", "ar");
    h.send(h.msg({ type: "ready" }));
    h.bridge.rebind();
    expect(h.posted.at(-1)).toEqual({ v: 1, generation: 2, type: "appearance", mode: "dark", lang: "ar" });
    expect(() => h.bridge.setAppearance("neon" as never, "en")).toThrow(RangeError);
  });

  it("applies mode/lang/dir in the frame and ignores junk", () => {
    const attrs = new Map<string, string>();
    const root = { setAttribute: (n: string, v: string) => void attrs.set(n, v), getAttribute: (n: string) => attrs.get(n) ?? null };
    expect(applyAppearance(root, { type: "appearance", mode: "dark", lang: "ar" })).toBe(true);
    expect(Object.fromEntries(attrs)).toEqual({ "data-lawh-mode": "dark", "data-lawh-lang": "ar", dir: "rtl" });
    expect(applyAppearance(root, { type: "appearance", mode: "<script>", lang: "ar" })).toBe(false);
    expect(applyAppearance(root, "appearance")).toBe(false);
  });

  it("rewrites the html start tag and keeps other attributes", () => {
    const out = preserveRootAttributes('<!doctype html><html lang="en" data-lawh-mode="light" class="x"><body></body></html>', "dark", "ar");
    expect(out).toContain('<html lang="en" class="x" data-lawh-mode="dark" data-lawh-lang="ar">');
    expect(out.match(/data-lawh-mode/g)?.length).toBe(1);
    expect(preserveRootAttributes("<p>x</p>", "light", "en")).toBe('<html data-lawh-mode="light" data-lawh-lang="en"><p>x</p></html>');
    expect(preserveRootAttributes("<HTML DATA-LAWH-LANG=en dir='ltr'>", "dark", "en")).toBe(`<HTML dir='ltr' data-lawh-mode="dark" data-lawh-lang="en">`.replace("<HTML", "<html"));
    expect(preserveRootAttributes("<htmlx><p>", "light", "en")).toBe('<html data-lawh-mode="light" data-lawh-lang="en"><htmlx><p></html>');
  });

  it("stays linear on adversarial markup", () => {
    const evil = `<html${" ".repeat(200_000)}data-lawh-mode${" ".repeat(200_000)}x`;
    const t0 = performance.now();
    preserveRootAttributes(evil, "light", "en");
    preserveRootAttributes("<html".repeat(50_000), "light", "en");
    preserveRootAttributes(`<html ${'a="'.repeat(50_000)}>`, "light", "en");
    expect(performance.now() - t0).toBeLessThan(1000);
  });
});
