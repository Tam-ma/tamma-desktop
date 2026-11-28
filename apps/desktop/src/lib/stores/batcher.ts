/**
 * Frame-aligned event batcher for the singleton IPC store.
 *
 * Events are queued and flushed together so N daemon events cost one reactive
 * update instead of N. The window is 16 ms (one 60 Hz frame) under normal load
 * and widens to 33 ms (30 fps) while bursts persist, halving render churn
 * during heavy streaming without exceeding the 50 ms event-to-render budget.
 */

export interface BatcherScheduler {
  set(fn: () => void, ms: number): unknown;
  clear(handle: unknown): void;
}

const timeoutScheduler: BatcherScheduler = {
  set: (fn, ms) => setTimeout(fn, ms),
  clear: (h) => clearTimeout(h as ReturnType<typeof setTimeout>),
};

export interface BatcherOptions {
  /** Normal flush window (ms). */
  intervalMs?: number;
  /** Flush window while a burst persists (ms). */
  burstIntervalMs?: number;
  /** A flush at least this large marks the stream as bursting. */
  burstThreshold?: number;
  /** Hard cap: flush synchronously once this many events are queued. */
  maxQueue?: number;
  scheduler?: BatcherScheduler;
}

export interface BatcherStats {
  batches: number;
  events: number;
  maxBatch: number;
  bursting: boolean;
}

export const FRAME_MS = 16;
export const BURST_FRAME_MS = 33;

export class EventBatcher<T> {
  private queue: T[] = [];
  private handle: unknown = null;
  private bursting = false;
  private disposed = false;
  private readonly o: Required<BatcherOptions>;
  readonly stats: BatcherStats = { batches: 0, events: 0, maxBatch: 0, bursting: false };

  constructor(
    private readonly flush: (batch: T[]) => void,
    options: BatcherOptions = {},
  ) {
    this.o = {
      intervalMs: FRAME_MS,
      burstIntervalMs: BURST_FRAME_MS,
      burstThreshold: 32,
      maxQueue: 4096,
      scheduler: timeoutScheduler,
      ...options,
    };
  }

  /** Current flush window, adapting to load. */
  get windowMs(): number {
    return this.bursting ? this.o.burstIntervalMs : this.o.intervalMs;
  }

  get pending(): number {
    return this.queue.length;
  }

  push(event: T): void {
    if (this.disposed) return;
    this.queue.push(event);
    if (this.queue.length >= this.o.maxQueue) {
      this.drain();
      return;
    }
    if (this.handle === null) {
      this.handle = this.o.scheduler.set(() => this.drain(), this.windowMs);
    }
  }

  /** Flush everything queued now (also used by tests and on teardown). */
  drain(): void {
    if (this.handle !== null) {
      this.o.scheduler.clear(this.handle);
      this.handle = null;
    }
    if (this.queue.length === 0) {
      // An empty window ends any burst.
      this.bursting = false;
      this.stats.bursting = false;
      return;
    }
    const batch = this.queue;
    this.queue = [];
    this.bursting = batch.length >= this.o.burstThreshold;
    this.stats.batches += 1;
    this.stats.events += batch.length;
    this.stats.maxBatch = Math.max(this.stats.maxBatch, batch.length);
    this.stats.bursting = this.bursting;
    this.flush(batch);
  }

  dispose(): void {
    if (this.handle !== null) this.o.scheduler.clear(this.handle);
    this.handle = null;
    this.queue = [];
    this.disposed = true;
  }
}
