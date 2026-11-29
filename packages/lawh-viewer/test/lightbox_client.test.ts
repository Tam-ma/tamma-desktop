import { describe, expect, it } from "vitest";

import { LawhClient, LawhClientError } from "../src/client.js";
import { CLOSED, MAX_ZOOM, onKey, openAt, pan, renderMode, zoomBy, type MediaItem } from "../src/lightbox.js";

const items: MediaItem[] = [
  { kind: "image", src: "a.png", alt: "a" },
  { kind: "svg", src: "b.svg", alt: "b" },
  { kind: "video", src: "c.mp4", alt: "c" },
];

describe("lightbox", () => {
  it("mirrors arrows in RTL and wraps", () => {
    const s = openAt(items, 0, "thumb-0");
    expect(onKey(s, "ArrowRight", 3, "ltr").state.index).toBe(1);
    expect(onKey(s, "ArrowRight", 3, "rtl").state.index).toBe(2);
    expect(onKey(s, "ArrowLeft", 3, "rtl").state.index).toBe(1);
  });

  it("clamps zoom and pan, and returns focus on close", () => {
    let s = openAt(items, 1, "thumb-1");
    for (let i = 0; i < 20; i += 1) s = zoomBy(s, 1);
    expect(s.zoom).toBe(MAX_ZOOM);
    s = pan(s, 100, -100, "ltr");
    expect(s.panX).toBe(1.5);
    expect(s.panY).toBe(-1.5);
    expect(pan(openAt(items, 0, null), 0.2, 0, "rtl").panX).toBe(0);
    s = zoomBy(s, -10);
    expect([s.zoom, s.panX, s.panY]).toEqual([1, 0, 0]);
    const closed = onKey(s, "Escape", 3, "ltr");
    expect(closed.state).toEqual(CLOSED);
    expect(closed.focus).toBe("thumb-1");
  });

  it("renders SVG only through img", () => {
    expect(renderMode(items[1] as MediaItem)).toBe("img");
    expect(renderMode(items[2] as MediaItem)).toBe("video");
    expect(openAt([], 3, null)).toEqual(CLOSED);
  });
});

describe("client SDK", () => {
  it("sends CAS answers with idempotency keys and maps errors", async () => {
    const calls: [string, Record<string, unknown>][] = [];
    const client = new LawhClient(async (method, params) => {
      calls.push([method, params]);
      if (method === "lawh.comments") throw Object.assign(new Error("boom"), { code: "LAWH.NOT_FOUND" });
      return { decisions: [], commentId: "cm_1", settled: true };
    });
    await client.answer({ decisionId: "dc_1", revision: 2, answerSeq: 5 }, "yes", "ok");
    const [, p] = calls[0] ?? ["", {}];
    expect(p).toMatchObject({ decision_id: "dc_1", revision: 2, option_id: "yes", expected_seq: 5, notes: "ok" });
    expect(String(p["idempotency_key"])).toMatch(/^[0-9a-f]{32}$/);
    expect(await client.post({ page: "home" }, "hi", "intro")).toBe("cm_1");
    expect(calls[1]?.[1]).toMatchObject({ page: "home", body: "hi", section_id: "intro" });
    await expect(client.comments({ page: "home" })).rejects.toMatchObject({ code: "LAWH.NOT_FOUND" });
    await expect(client.comments({ page: "home" })).rejects.toBeInstanceOf(LawhClientError);
  });
});
