/**
 * Content-free push wake handling (UX §7, D7-3 AC8, D7-5 D1).
 *
 * The APNs/FCM data payload is exactly `{ wakeCode }` — an opaque code. The
 * handler never reads anything else from a push: it validates the shape,
 * triggers an E2EE sync, and only then derives notifications *locally* from
 * the synced cache. A payload carrying any other field is refused (it would
 * mean content leaked into the push channel) and nothing from it is shown.
 * The push is an accelerator; the cursor is the truth.
 */

import { WAKE_CODE_PATTERN, type WakePayload } from "../contracts/relay";
import type { MobileCache } from "../contracts/model";
import type { SyncResult } from "../sync/syncClient";
import { evaluateNotifications, type LocalNotification, type NotificationLedger, type NotificationPrefs } from "./evaluate";

export type WakeParseResult =
  | { readonly ok: true; readonly payload: WakePayload }
  | { readonly ok: false; readonly error: "malformed" | "not-content-free" };

export function parseWakePayload(raw: unknown): WakeParseResult {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) return { ok: false, error: "malformed" };
  const keys = Object.keys(raw);
  if (keys.length !== 1 || keys[0] !== "wakeCode") {
    return { ok: false, error: keys.includes("wakeCode") ? "not-content-free" : "malformed" };
  }
  const wakeCode = (raw as { wakeCode: unknown }).wakeCode;
  if (typeof wakeCode !== "string" || !WAKE_CODE_PATTERN.test(wakeCode)) return { ok: false, error: "malformed" };
  return { ok: true, payload: Object.freeze({ wakeCode }) };
}

export interface LocalNotifier {
  present(notification: LocalNotification): Promise<void>;
  dismiss(id: string): Promise<void>;
  setBadge(count: number): Promise<void>;
}

/** The single honest fallback when the E2EE channel cannot sync. */
export const RECONNECT_NOTIFICATION: LocalNotification = Object.freeze({
  id: "wake:reconnect",
  category: "decision",
  objectId: "",
  title: "Tamma",
  body: "workstation needs you — reconnect to see details",
  deepLink: "tamma://inbox",
  timeSensitive: false,
});

export interface WakeHandlerDeps {
  readonly syncNow: () => Promise<SyncResult>;
  readonly cache: () => MobileCache;
  readonly prefs: () => NotificationPrefs;
  readonly notifier: LocalNotifier;
  readonly now: () => number;
  readonly tzOffsetMinutes?: number;
  /** Live Activity / widget refresh after a successful sync. */
  readonly afterSync?: (cache: MobileCache) => void;
}

export type WakeOutcome =
  | { readonly kind: "refused"; readonly error: "malformed" | "not-content-free" }
  | { readonly kind: "sync-failed"; readonly reason: string }
  | { readonly kind: "rendered"; readonly presented: readonly LocalNotification[]; readonly dismissed: readonly string[]; readonly badge: number };

export class WakeHandler {
  readonly #deps: WakeHandlerDeps;
  #ledger: NotificationLedger = new Map();

  constructor(deps: WakeHandlerDeps) {
    this.#deps = deps;
  }

  async handle(raw: unknown): Promise<WakeOutcome> {
    const parsed = parseWakePayload(raw);
    if (!parsed.ok) return { kind: "refused", error: parsed.error };
    return this.evaluateAfterSync();
  }

  /** Shared by push wakes and background/foreground sync completions. */
  async evaluateAfterSync(): Promise<WakeOutcome> {
    const result = await this.#deps.syncNow();
    if (!result.ok) {
      await this.#deps.notifier.present(RECONNECT_NOTIFICATION);
      return { kind: "sync-failed", reason: result.reason };
    }
    const cache = this.#deps.cache();
    const evaluation = evaluateNotifications(cache, this.#deps.prefs(), this.#ledger, this.#deps.now(), this.#deps.tzOffsetMinutes ?? 0);
    this.#ledger = evaluation.ledger;
    await this.#deps.notifier.dismiss(RECONNECT_NOTIFICATION.id);
    for (const id of evaluation.dismiss) await this.#deps.notifier.dismiss(id);
    for (const n of evaluation.notifications) await this.#deps.notifier.present(n);
    await this.#deps.notifier.setBadge(evaluation.badge);
    this.#deps.afterSync?.(cache);
    return { kind: "rendered", presented: evaluation.notifications, dismissed: evaluation.dismiss, badge: evaluation.badge };
  }
}
