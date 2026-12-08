/**
 * #590: answered approvals whose records the store has not taken yet.
 *
 * Tamma keeps those records and tries again, never dropping one (#578). It says so in two
 * places, and Desktop reads both:
 * - a live `store_write_failed` event on each running turn (Desktop sees the turns it reads);
 * - `APPROVAL_RECORDS_PENDING` in `daemon.health.check`, until every record is written.
 *
 * The health check is what clears it: a live event shows the warning at once and brings the
 * next check forward, and the first check without the finding takes the warning away.
 */
import { arr, obj, s } from "../ipc/daemon-ops";
import type { TurnStreamEvent } from "../usage/provider-setup";

export const PENDING_CODE = "APPROVAL_RECORDS_PENDING";
/** How often the check runs while nothing is wrong (on connecting it runs at once). */
export const QUIET_CHECK_MS = 120_000;
/** How often the check runs while records wait, so the warning goes soon after they are written. */
export const TROUBLE_CHECK_MS = 10_000;
/** After a live event: a stale one (read again after a reconnect) is taken away this soon. */
export const AFTER_EVENT_CHECK_MS = 2_000;

/**
 * The waiting records a health-check answer reports: `0` when it reports none, the number
 * (or `null` when its text gives none) when it does, `undefined` when it is not an answer.
 */
export function pendingFromHealth(raw: unknown): number | null | undefined {
  const v = obj(raw);
  if (!Array.isArray(v["findings"])) return undefined;
  const finding = arr(v["findings"]).map(obj).find((f) => f["code"] === PENDING_CODE);
  if (!finding) return 0;
  const count = Number.parseInt(s(finding["detail"]), 10);
  return Number.isFinite(count) && count > 0 ? count : null;
}

class ApprovalRecords {
  /** Records wait to be written. */
  pending = $state(false);
  /** How many, when Tamma said. */
  waiting = $state<number | null>(null);

  private reschedule: ((ms: number) => void) | null = null;
  /** Bumped by each live `store_write_failed`: a check answered from before one is stale. */
  private eventSeq = 0;

  /** Live turn events: a `store_write_failed` shows the warning now and checks again soon. */
  noteTurnEvents(events: readonly TurnStreamEvent[]): void {
    const failed = events.filter((e) => e.storeWriteFailed).at(-1)?.storeWriteFailed;
    if (!failed) return;
    this.eventSeq += 1;
    this.pending = true;
    this.waiting = failed.waiting > 0 ? failed.waiting : null;
    this.reschedule?.(AFTER_EVENT_CHECK_MS);
  }

  /** A health-check answer. Anything that is not one leaves the warning as it is. */
  applyHealth(raw: unknown): void {
    const count = pendingFromHealth(raw);
    if (count === undefined) return;
    this.pending = count !== 0;
    this.waiting = count === 0 ? null : count;
  }

  /**
   * Runs `check` now and then every {@link QUIET_CHECK_MS}, or every {@link TROUBLE_CHECK_MS}
   * while records wait. A failed check changes nothing. Returns the stop function, which also
   * clears the warning: without a connection Desktop cannot know, and the status bar says offline.
   */
  watch(check: () => Promise<unknown>): () => void {
    let stopped = false;
    let running = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const schedule = (ms: number) => {
      if (stopped) return;
      clearTimeout(timer);
      timer = setTimeout(() => void run(), ms);
    };
    const run = async () => {
      if (stopped || running) return;
      running = true;
      const seq = this.eventSeq;
      let stale = false;
      try {
        const answer = await check();
        // A live event came while this check was out: its answer may predate the failure,
        // so it neither clears the warning nor delays the check the event asked for.
        stale = this.eventSeq !== seq;
        if (!stopped && !stale) this.applyHealth(answer);
      } catch {
        // An engine without the check, or a dropped link: try again on the next round.
        stale = this.eventSeq !== seq;
      } finally {
        running = false;
        schedule(stale ? AFTER_EVENT_CHECK_MS : this.pending ? TROUBLE_CHECK_MS : QUIET_CHECK_MS);
      }
    };
    this.reschedule = schedule;
    void run();
    return () => {
      stopped = true;
      clearTimeout(timer);
      if (this.reschedule === schedule) this.reschedule = null;
      this.reset();
    };
  }

  reset(): void {
    this.pending = false;
    this.waiting = null;
  }
}

export const approvalRecords = new ApprovalRecords();
