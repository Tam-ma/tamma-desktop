import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BURST_FRAME_MS, EventBatcher, FRAME_MS } from "./batcher";

describe("EventBatcher (16 ms / 30 fps batching)", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("coalesces events inside one 16 ms window into a single flush", () => {
    const flush = vi.fn();
    const b = new EventBatcher<number>(flush);
    b.push(1);
    b.push(2);
    vi.advanceTimersByTime(FRAME_MS - 1);
    b.push(3);
    expect(flush).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(flush).toHaveBeenCalledTimes(1);
    expect(flush).toHaveBeenCalledWith([1, 2, 3]);
    expect(b.stats).toMatchObject({ batches: 1, events: 3, maxBatch: 3 });
  });

  it("widens to 33 ms (30 fps) during bursts and recovers after a quiet window", () => {
    const flush = vi.fn();
    const b = new EventBatcher<number>(flush, { burstThreshold: 4 });
    for (let i = 0; i < 4; i++) b.push(i);
    vi.advanceTimersByTime(FRAME_MS);
    expect(flush).toHaveBeenCalledTimes(1);
    expect(b.windowMs).toBe(BURST_FRAME_MS);

    b.push(99);
    vi.advanceTimersByTime(FRAME_MS);
    expect(flush).toHaveBeenCalledTimes(1); // still waiting: burst window
    vi.advanceTimersByTime(BURST_FRAME_MS - FRAME_MS);
    expect(flush).toHaveBeenCalledTimes(2);
    expect(b.windowMs).toBe(FRAME_MS); // small batch ends the burst
  });

  it("flushes synchronously when the queue cap is hit", () => {
    const flush = vi.fn();
    const b = new EventBatcher<number>(flush, { maxQueue: 3 });
    b.push(1);
    b.push(2);
    b.push(3);
    expect(flush).toHaveBeenCalledWith([1, 2, 3]);
    vi.advanceTimersByTime(100);
    expect(flush).toHaveBeenCalledTimes(1);
  });

  it("drops queued events and ignores pushes after dispose", () => {
    const flush = vi.fn();
    const b = new EventBatcher<number>(flush);
    b.push(1);
    b.dispose();
    b.push(2);
    vi.advanceTimersByTime(100);
    expect(flush).not.toHaveBeenCalled();
    expect(b.pending).toBe(0);
  });
});
