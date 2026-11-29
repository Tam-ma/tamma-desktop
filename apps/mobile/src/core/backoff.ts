/** Exponential retry backoff with full jitter (bounded; deterministic under an injected random). */

export interface BackoffPolicy {
  readonly baseMs: number;
  readonly capMs: number;
}

export const DEFAULT_BACKOFF: BackoffPolicy = Object.freeze({ baseMs: 1_000, capMs: 60_000 });

/**
 * Delay before retry number `attempt` (1-based). The ceiling doubles per
 * attempt up to `capMs`; the delay is uniform in `[ceiling/2, ceiling]` so
 * retries never collapse to zero yet still de-synchronise across devices.
 */
export function backoffDelay(attempt: number, policy: BackoffPolicy, random: () => number): number {
  const n = Math.max(1, Math.floor(attempt));
  const ceiling = Math.min(policy.capMs, policy.baseMs * 2 ** (n - 1));
  const r = Math.min(1, Math.max(0, random()));
  return Math.round(ceiling / 2 + (ceiling / 2) * r);
}
