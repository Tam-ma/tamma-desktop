/**
 * Reversible actions (Story D6-5 AC1–AC6).
 *
 * The taxonomy table below IS the contract (and the test source): every
 * inbox-family action is reversible in place or reversible with a stated cost;
 * nothing in the family is irreversible. Each action is recorded in the action
 * history with its inverse, the in-place undo chip lives 8 s (paused while
 * hovered/focused), and after it expires the inverse stays available from the
 * history drawer forever.
 *
 * Invariant (D6-2 AC10 / D6-5 AC5): snooze, pin and archive change only where
 * a card is listed — never the pending-decision count. The escalation badge
 * reads `daemon.pendingDecisions` directly and this store has no say in it.
 */
import { announcer } from "../a11y/announcer.svelte";
import { i18n, type MessageKey } from "../i18n/i18n.svelte";

export type ReversibleKind = "pin" | "unpin" | "snooze" | "unsnooze" | "settle" | "unsettle" | "archive" | "unarchive";
export type ReversibilityClass = "in_place" | "with_cost";

export const REVERSIBILITY: Readonly<Record<ReversibleKind, { inverse: ReversibleKind; class: ReversibilityClass; label: MessageKey }>> = {
  pin: { inverse: "unpin", class: "in_place", label: "action.pin" },
  unpin: { inverse: "pin", class: "in_place", label: "action.unpin" },
  snooze: { inverse: "unsnooze", class: "in_place", label: "action.snooze" },
  unsnooze: { inverse: "snooze", class: "in_place", label: "action.unsnooze" },
  archive: { inverse: "unarchive", class: "in_place", label: "action.archive" },
  unarchive: { inverse: "archive", class: "in_place", label: "action.unarchive" },
  settle: { inverse: "unsettle", class: "with_cost", label: "action.settle" },
  unsettle: { inverse: "settle", class: "with_cost", label: "action.unsettle" },
};

export const UNDO_WINDOW_MS = 8000;
export const INBOX_STORAGE_KEY = "tamma.desktop.inbox.v1";

export interface CardFlags {
  pinned: boolean;
  snoozedUntil: number | null;
  archived: boolean;
  settled: boolean;
}

export interface ActionRecord {
  id: string;
  kind: ReversibleKind;
  targetId: string;
  targetLabel: string;
  at: number;
  actor: string;
  /** Snooze wake time (ms) when the action was a snooze. */
  until: number | null;
  /** How a pin+snooze conflict was resolved, when one was asked. */
  resolution: "snooze_wins" | "pin_wins" | null;
  /** Set when this record was undone (by the chip or from history). */
  undoneBy: string | null;
}

export type PerformResult =
  | { ok: true; record: ActionRecord }
  | { ok: false; reason: "conflict_pinned" | "pending_decision" | "noop"; message: string };

export interface PerformOptions {
  until?: number | undefined;
  resolution?: "snooze_wins" | "pin_wins" | undefined;
  /** Settle is blocked while the target still has a pending decision. */
  pendingDecisions?: number | undefined;
}

export interface UndoChip {
  record: ActionRecord;
  remaining: number;
  paused: boolean;
}

export interface Clock {
  now(): number;
  setTimeout(fn: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

const realClock: Clock = {
  now: () => Date.now(),
  setTimeout: (fn, ms) => setTimeout(fn, ms),
  clearTimeout: (h) => clearTimeout(h as ReturnType<typeof setTimeout>),
};

const EMPTY: CardFlags = { pinned: false, snoozedUntil: null, archived: false, settled: false };

function safeStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

/** Snooze presets with the wake time shown before choosing (AC5). */
export function snoozePresets(now: number): { id: "1h" | "4h" | "tomorrow"; until: number }[] {
  const tomorrow = new Date(now);
  tomorrow.setDate(tomorrow.getDate() + 1);
  tomorrow.setHours(9, 0, 0, 0);
  return [
    { id: "1h", until: now + 3_600_000 },
    { id: "4h", until: now + 4 * 3_600_000 },
    { id: "tomorrow", until: tomorrow.getTime() },
  ];
}

export class ReversibleStore {
  flags = $state<Record<string, CardFlags>>({});
  history = $state<ActionRecord[]>([]);
  undo = $state<UndoChip | null>(null);
  historyOpen = $state(false);

  private timer: unknown = null;
  private startedAt = 0;
  private seq = 0;

  constructor(
    private readonly clock: Clock = realClock,
    private readonly storage: Storage | null = safeStorage(),
  ) {
    this.load();
  }

  flagsOf(id: string): CardFlags {
    return this.flags[id] ?? EMPTY;
  }

  isSnoozed(id: string, now: number = this.clock.now()): boolean {
    const until = this.flagsOf(id).snoozedUntil;
    return until !== null && until > now;
  }

  /** Cards hidden from the default view (snoozed or archived) — never their badge. */
  isHidden(id: string, now: number = this.clock.now()): boolean {
    return this.flagsOf(id).archived || this.isSnoozed(id, now);
  }

  historyFor(targetId: string): ActionRecord[] {
    return this.history.filter((r) => r.targetId === targetId);
  }

  perform(kind: ReversibleKind, targetId: string, targetLabel: string, opts: PerformOptions = {}): PerformResult {
    const cur = { ...this.flagsOf(targetId) };
    if (kind === "snooze" && cur.pinned && !opts.resolution) {
      return { ok: false, reason: "conflict_pinned", message: i18n.t("reversible.conflict") };
    }
    if (kind === "settle" && (opts.pendingDecisions ?? 0) > 0) {
      return { ok: false, reason: "pending_decision", message: i18n.t("reversible.settleBlocked") };
    }
    const now = this.clock.now();
    let until: number | null = null;
    switch (kind) {
      case "pin":
        if (cur.pinned) return this.noop();
        cur.pinned = true;
        break;
      case "unpin":
        if (!cur.pinned) return this.noop();
        cur.pinned = false;
        break;
      case "snooze":
        until = opts.until ?? now + 3_600_000;
        if (opts.resolution === "snooze_wins") cur.pinned = false;
        if (opts.resolution === "pin_wins") return this.noop();
        cur.snoozedUntil = until;
        break;
      case "unsnooze":
        if (cur.snoozedUntil === null) return this.noop();
        // Remember the wake time so undoing the unsnooze restores it exactly.
        until = cur.snoozedUntil;
        cur.snoozedUntil = null;
        break;
      case "archive":
        if (cur.archived) return this.noop();
        cur.archived = true;
        break;
      case "unarchive":
        if (!cur.archived) return this.noop();
        cur.archived = false;
        break;
      case "settle":
        if (cur.settled) return this.noop();
        cur.settled = true;
        break;
      case "unsettle":
        if (!cur.settled) return this.noop();
        cur.settled = false;
        break;
    }
    this.flags[targetId] = cur;
    const record: ActionRecord = { id: `act-${now}-${++this.seq}`, kind, targetId, targetLabel, at: now, actor: "you", until, resolution: opts.resolution ?? null, undoneBy: null };
    this.history = [...this.history.slice(-499), record];
    this.save();
    this.showUndo(record);
    announcer.announce("reversible", { action: i18n.t(REVERSIBILITY[kind].label), target: targetLabel, until: until ? i18n.time(until) : "" });
    return { ok: true, record };
  }

  private noop(): PerformResult {
    return { ok: false, reason: "noop", message: i18n.t("reversible.noop") };
  }

  /** Execute the exact inverse of a recorded action (chip or history drawer). */
  revert(recordId: string): PerformResult {
    const record = this.history.find((r) => r.id === recordId);
    if (!record || record.undoneBy) return this.noop();
    const inverse = REVERSIBILITY[record.kind].inverse;
    const prior = { ...this.flagsOf(record.targetId) };
    // Undoing "snooze wins" also restores the pin it displaced.
    const restorePin = record.kind === "snooze" && record.resolution === "snooze_wins";
    const result = this.perform(inverse, record.targetId, record.targetLabel, inverse === "snooze" ? { until: record.until ?? undefined, resolution: prior.pinned ? "snooze_wins" : undefined } : {});
    if (result.ok) {
      record.undoneBy = result.record.id;
      if (restorePin) this.flags[record.targetId] = { ...this.flagsOf(record.targetId), pinned: true };
      this.history = [...this.history];
      this.save();
      // Undoing must not offer to undo the undo from the chip.
      if (this.undo?.record.id === result.record.id) this.dismissUndo();
    }
    return result;
  }

  // -- 8 s undo chip ------------------------------------------------------------

  private showUndo(record: ActionRecord): void {
    this.clearTimer();
    this.undo = { record, remaining: UNDO_WINDOW_MS, paused: false };
    this.arm(UNDO_WINDOW_MS);
  }

  private arm(ms: number): void {
    this.startedAt = this.clock.now();
    this.timer = this.clock.setTimeout(() => {
      this.timer = null;
      this.undo = null;
    }, ms);
  }

  private clearTimer(): void {
    if (this.timer !== null) this.clock.clearTimeout(this.timer);
    this.timer = null;
  }

  /** Hover/focus on the chip: never count down under the user's cursor. */
  pauseUndo(): void {
    const u = this.undo;
    if (!u || u.paused) return;
    this.clearTimer();
    this.undo = { ...u, paused: true, remaining: Math.max(0, u.remaining - (this.clock.now() - this.startedAt)) };
  }

  resumeUndo(): void {
    const u = this.undo;
    if (!u || !u.paused) return;
    this.undo = { ...u, paused: false };
    this.arm(u.remaining);
  }

  undoNow(): PerformResult {
    const u = this.undo;
    if (!u) return this.noop();
    this.dismissUndo();
    return this.revert(u.record.id);
  }

  dismissUndo(): void {
    this.clearTimer();
    this.undo = null;
  }

  // -- persistence ---------------------------------------------------------------

  private load(): void {
    try {
      const raw = JSON.parse(this.storage?.getItem(INBOX_STORAGE_KEY) ?? "null") as unknown;
      if (!raw || typeof raw !== "object") return;
      const r = raw as { flags?: unknown; history?: unknown };
      if (r.flags && typeof r.flags === "object") {
        for (const [id, f] of Object.entries(r.flags as Record<string, unknown>)) {
          if (!f || typeof f !== "object") continue;
          const x = f as Record<string, unknown>;
          this.flags[id] = { pinned: x["pinned"] === true, snoozedUntil: typeof x["snoozedUntil"] === "number" ? x["snoozedUntil"] : null, archived: x["archived"] === true, settled: x["settled"] === true };
        }
      }
      if (Array.isArray(r.history)) {
        this.history = r.history.filter((h): h is ActionRecord => !!h && typeof h === "object" && typeof (h as ActionRecord).id === "string" && (h as ActionRecord).kind in REVERSIBILITY).slice(-500);
      }
    } catch {
      // Corrupt or unavailable storage: start clean.
    }
  }

  private save(): void {
    try {
      this.storage?.setItem(INBOX_STORAGE_KEY, JSON.stringify({ flags: this.flags, history: this.history }));
    } catch {
      // Best effort.
    }
  }

  /** Forget everything (tests). */
  clear(): void {
    this.clearTimer();
    this.flags = {};
    this.history = [];
    this.undo = null;
    this.historyOpen = false;
  }
}

export const reversible = new ReversibleStore();
