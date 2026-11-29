/**
 * The six-state offline queue taxonomy — a product contract shared with the
 * desktop's remote-command audit view (UX §5.2, epic D7 principles):
 *
 *   queued-local → sending → delivered → acked | failed | superseded
 *
 * Relay holds (D7-3) fold into this taxonomy instead of adding states: a held
 * frame stays `sending` with a `held` annotation until the relay or host
 * reports otherwise, and a relay expiry lands `failed: expired — not delivered`.
 */

export const QUEUE_STATES = ["queued-local", "sending", "delivered", "acked", "failed", "superseded"] as const;
export type QueueState = (typeof QUEUE_STATES)[number];

export const TERMINAL_QUEUE_STATES: ReadonlySet<QueueState> = new Set<QueueState>(["acked", "failed", "superseded"]);

/**
 * Every legal edge. `sending → queued-local` is the "no receipt, retry later"
 * edge (same command id, so the daemon dedupes). `queued-local → failed` is
 * only the local 24 h expiry of an item that never left the phone
 * ("expired — not delivered", never a fake `sending` hop). `failed →
 * queued-local` is only reachable through an explicit user retry of a
 * retryable failure.
 */
export const QUEUE_TRANSITIONS: Readonly<Record<QueueState, readonly QueueState[]>> = Object.freeze({
  "queued-local": ["sending", "superseded", "failed"],
  sending: ["queued-local", "delivered", "acked", "failed"],
  delivered: ["acked", "failed"],
  acked: [],
  failed: ["queued-local"],
  superseded: [],
});

export function canTransition(from: QueueState, to: QueueState): boolean {
  return QUEUE_TRANSITIONS[from].includes(to);
}

export type QueueFailureCode =
  | "conflict"
  | "rejected"
  | "expired-not-delivered"
  | "delivery-unconfirmed"
  | "refused"
  | "too-large";

export interface QueueFailure {
  readonly code: QueueFailureCode;
  /** Verbatim daemon/relay reason — never a generic "failed". */
  readonly reason: string;
  readonly retryable: boolean;
  readonly conflict: { readonly by: string; readonly at: number } | null;
}

/** Rendered copy per state (UX §5.2 table). */
export const QUEUE_STATE_COPY: Readonly<Record<QueueState, string>> = Object.freeze({
  "queued-local": "On your phone — will send when connected",
  sending: "Sending…",
  delivered: "Delivered to workstation",
  acked: "Applied",
  failed: "Failed",
  superseded: "Not sent — a newer prompt replaced it",
});
