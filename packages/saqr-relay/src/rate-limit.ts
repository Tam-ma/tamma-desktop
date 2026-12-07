import type { BucketSpec } from "@tamma/saqr-protocol/protocol";

/**
 * Token bucket. Buckets live in DO memory: they reset if the DO hibernates,
 * which only happens after the sockets went idle — i.e. when the bucket would
 * have refilled anyway — so no persistence (and no per-frame write) is needed.
 */
export class TokenBucket {
  private tokens: number;
  private updatedAt: number;

  constructor(
    private readonly spec: BucketSpec,
    now: number,
  ) {
    this.tokens = spec.burst;
    this.updatedAt = now;
  }

  private refill(now: number): void {
    const elapsed = Math.max(0, now - this.updatedAt);
    this.tokens = Math.min(this.spec.burst, this.tokens + (elapsed / 1000) * this.spec.ratePerSec);
    this.updatedAt = now;
  }

  /** Whether `amount` tokens are available (without taking them). */
  check(amount: number, now: number): { ok: true } | { ok: false; retryAfterMs: number } {
    this.refill(now);
    if (amount <= this.tokens) return { ok: true };
    if (amount > this.spec.burst) return { ok: false, retryAfterMs: Number.MAX_SAFE_INTEGER };
    const deficit = amount - this.tokens;
    return { ok: false, retryAfterMs: Math.ceil((deficit / this.spec.ratePerSec) * 1000) };
  }

  take(amount: number): void {
    this.tokens -= amount;
  }
}

/** A bounded map of named buckets (one set per socket identity). */
export class BucketRegistry {
  private readonly buckets = new Map<string, TokenBucket>();

  constructor(private readonly maxEntries: number) {
    if (!Number.isInteger(maxEntries) || maxEntries < 1) {
      throw new RangeError("maxEntries must be a positive integer");
    }
  }

  get(key: string, spec: BucketSpec, now: number): TokenBucket {
    let bucket = this.buckets.get(key);
    if (!bucket) {
      if (this.buckets.size >= this.maxEntries) {
        const oldest = this.buckets.keys().next();
        if (!oldest.done) this.buckets.delete(oldest.value);
      }
      bucket = new TokenBucket(spec, now);
      this.buckets.set(key, bucket);
    }
    return bucket;
  }

  /**
   * Atomically take from every bucket or from none: a refused frame must not
   * drain one budget while failing another.
   */
  takeAll(
    entries: readonly { key: string; spec: BucketSpec; amount: number }[],
    now: number,
  ): { ok: true } | { ok: false; retryAfterMs: number } {
    const resolved = entries.map((e) => ({ bucket: this.get(e.key, e.spec, now), amount: e.amount }));
    let retryAfterMs = 0;
    for (const { bucket, amount } of resolved) {
      const result = bucket.check(amount, now);
      if (!result.ok) retryAfterMs = Math.max(retryAfterMs, result.retryAfterMs);
    }
    if (retryAfterMs > 0) return { ok: false, retryAfterMs };
    for (const { bucket, amount } of resolved) bucket.take(amount);
    return { ok: true };
  }

  forgetPrefix(prefix: string): void {
    for (const key of [...this.buckets.keys()]) if (key.startsWith(prefix)) this.buckets.delete(key);
  }

  get size(): number {
    return this.buckets.size;
  }
}
